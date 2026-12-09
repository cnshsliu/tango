//! The wait guard: a turn that is waiting instead of working gets told so, and a turn that has
//! run too long stops on its own terms.
//!
//! Some stalls cannot be caught by a test: a poll of a CI queue, a service that never comes up,
//! a proxy that hangs. They look like progress from the inside — every round trip succeeds, the
//! model keeps saying "checking again" — while the turn sits in `sleep` for half an hour and the
//! person who asked is watching a spinner. The model cannot see the wall clock; the harness can.
//!
//! Three things are counted per turn, each with a note that names the wait and the way out:
//! foreground `sleep` (cumulative seconds asked for in `bash`), the same tool call repeated in a
//! row (a poll loop), and plain wall-clock time. The wall clock also has a stop: past
//! `turnMinutes` the loop ends the turn and says so, because "the user decides" beats "the agent
//! decided to keep waiting".
//!
//! The guard is advisory except for that stop. It never blocks a call — a long build is work,
//! not waiting — and every limit can be set from `config.json` (`waitGuard`).

use serde_json::Value;
use std::time::{Duration, Instant};

/// When a turn counts as waiting, and when it has run too long.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// Cumulative foreground `sleep` seconds before the note; 0 disables it.
    pub sleep_seconds: f64,
    /// Wall-clock minutes before the first note (then at 2×, 4×, …); 0 disables the notes.
    pub minutes: f64,
    /// Identical calls in a row before the note; 0 disables it.
    pub repeats: u32,
    /// Wall-clock minutes after which the turn stops; 0 disables the stop.
    pub turn_minutes: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            sleep_seconds: 30.0,
            minutes: 15.0,
            repeats: 3,
            turn_minutes: 30.0,
        }
    }
}

/// What one look at the clock says.
#[derive(Debug, Default, PartialEq)]
pub struct Tick {
    /// Notes to hand the model at the next request.
    pub notes: Vec<String>,
    /// When set, the turn stops here with this note.
    pub stop: Option<String>,
}

pub struct WaitGuard {
    limits: Limits,
    start: Instant,
    slept: f64,
    slept_said: bool,
    last: Option<String>,
    streak: u32,
    repeat_said: bool,
    next_mark: f64,
}

impl WaitGuard {
    pub fn new(limits: Limits) -> Self {
        WaitGuard {
            limits,
            start: Instant::now(),
            slept: 0.0,
            slept_said: false,
            last: None,
            streak: 0,
            repeat_said: false,
            next_mark: limits.minutes,
        }
    }

    /// From `config["waitGuard"]`: absent or `true` is the default, `false` turns it off, and an
    /// object overrides single limits (`sleepSeconds`, `minutes`, `repeats`, `turnMinutes`).
    pub fn from_config(config: &Value) -> Option<WaitGuard> {
        let w = &config["waitGuard"];
        if w == &Value::Bool(false) {
            return None;
        }
        let mut limits = Limits::default();
        let num = |k: &str, fallback: f64, lo: f64, hi: f64| {
            w[k].as_f64()
                .filter(|n| n.is_finite())
                .map(|n| n.clamp(lo, hi))
                .unwrap_or(fallback)
        };
        limits.sleep_seconds = num("sleepSeconds", limits.sleep_seconds, 0.0, 86_400.0);
        limits.minutes = num("minutes", limits.minutes, 0.0, 1_440.0);
        limits.turn_minutes = num("turnMinutes", limits.turn_minutes, 0.0, 1_440.0);
        if let Some(n) = w["repeats"].as_f64() {
            limits.repeats = n.clamp(0.0, 100.0) as u32;
        }
        Some(WaitGuard::new(limits))
    }

    /// A turn starts: nothing from the previous one carries over.
    pub fn start(&mut self) {
        self.start_at(Instant::now());
    }

    pub fn start_at(&mut self, now: Instant) {
        self.start = now;
        self.slept = 0.0;
        self.slept_said = false;
        self.last = None;
        self.streak = 0;
        self.repeat_said = false;
        self.next_mark = self.limits.minutes;
    }

    /// When this turn's time budget runs out, if it has one: a tool that outlives it is killed
    /// there (the loop's own look at the clock only ever happens between calls, so a single
    /// long call would otherwise hold the turn for as long as it liked). None without a budget.
    pub fn deadline(&self) -> Option<Instant> {
        let minutes = self.limits.turn_minutes;
        (minutes > 0.0).then(|| self.start + Duration::from_secs_f64(minutes * 60.0))
    }

    /// Before a tool call runs: count what it is about to wait for.
    pub fn before_call(&mut self, name: &str, input: &Value) -> Vec<String> {
        let mut notes = Vec::new();
        if name == "bash" && input["background"] != Value::Bool(true) {
            self.slept += sleep_seconds(input["command"].as_str().unwrap_or(""));
            if self.limits.sleep_seconds > 0.0
                && !self.slept_said
                && self.slept >= self.limits.sleep_seconds
            {
                self.slept_said = true;
                notes.push(format!(
                    "[wait guard] This turn has asked for {} of foreground `sleep`. Waiting is not \
                     progress: if the thing you are waiting on is outside this turn, say where \
                     things stand and end the turn, or run the wait as a background process \
                     (`bash` with `background: true`) or a scheduled task (`tango task`).",
                    seconds(self.slept)
                ));
            }
        }
        if self.limits.repeats > 0 {
            let sig = format!("{name}\u{1}{input}");
            if self.last.as_deref() == Some(sig.as_str()) {
                self.streak += 1;
            } else {
                self.last = Some(sig);
                self.streak = 1;
                self.repeat_said = false;
            }
            if self.streak >= self.limits.repeats && !self.repeat_said {
                self.repeat_said = true;
                notes.push(format!(
                    "[wait guard] `{name}` has been called {} times in a row with the same input. \
                     A repeated probe is waiting in disguise: if the answer has not changed, \
                     report what you already know, or put the poll in the background and end the \
                     turn.",
                    self.streak
                ));
            }
        }
        notes
    }

    /// A look at the wall clock, taken between model round trips.
    pub fn at(&mut self, now: Instant) -> Tick {
        let mins = now.duration_since(self.start).as_secs_f64() / 60.0;
        if self.limits.turn_minutes > 0.0 && mins >= self.limits.turn_minutes {
            return Tick {
                notes: Vec::new(),
                stop: Some(format!(
                    "[wait guard] This turn has run {} minutes, so it stops here — everything \
                     done so far is saved. Say “continue” to carry on with it, or raise \
                     `waitGuard.turnMinutes` in ~/.tango/config.json.",
                    mins.floor()
                )),
            };
        }
        let mut tick = Tick::default();
        if self.limits.minutes > 0.0 && mins >= self.next_mark {
            tick.notes.push(format!(
                "[wait guard] This turn has run {} minutes. If you are waiting on something, \
                 stop and say what is done, what is still running and what comes next; real \
                 work may continue.",
                mins.floor()
            ));
            // 15 → 30 → 60: a long working turn gets reminded, not nagged (and a clock jump
            // moves the next mark past the new time instead of firing again at once)
            self.next_mark = mins.max(self.next_mark) * 2.0;
        }
        tick
    }
}

/// Seconds as the note says them: `45s`, `2m10s`, `1h`.
fn seconds(total: f64) -> String {
    let t = total.round() as u64;
    match t {
        0..=59 => format!("{t}s"),
        60..=3599 if t % 60 == 0 => format!("{}m", t / 60),
        60..=3599 => format!("{}m{}s", t / 60, t % 60),
        _ if t % 3600 == 0 => format!("{}h", t / 3600),
        _ => format!("{}h{}m", t / 3600, (t % 3600) / 60),
    }
}

/// Seconds of foreground `sleep` a shell command asks for, as written: `sleep 30`, `sleep 5m`,
/// `until curl -s …; do sleep 1; done` counts the 1. Quotes are respected (a `sleep` inside them
/// is text), `background: true` calls are not counted at all (the caller skips them), and
/// anything that is not a literal duration counts as nothing.
pub fn sleep_seconds(command: &str) -> f64 {
    let mut total = 0.0;
    for segment in segments(command) {
        let words = words(&segment);
        let mut i = 0;
        // shell keywords that can stand in front of a command
        while i < words.len() && matches!(words[i].as_str(), "do" | "then" | "else" | "if" | "while" | "until" | "!" | "time") {
            i += 1;
        }
        if words.get(i).map(String::as_str) != Some("sleep") {
            continue;
        }
        for w in &words[i + 1..] {
            if let Some(s) = duration(w) {
                total += s;
            }
        }
    }
    total
}

/// A duration argument: `30`, `0.5`, `5s`, `2m`, `1h`, `1d`, `infinity`.
fn duration(word: &str) -> Option<f64> {
    let w = word.trim().to_ascii_lowercase();
    if w.is_empty() {
        return None;
    }
    let (n, unit): (&str, f64) = match w.chars().last()? {
        's' => (&w[..w.len() - 1], 1.0),
        'm' => (&w[..w.len() - 1], 60.0),
        'h' => (&w[..w.len() - 1], 3600.0),
        'd' => (&w[..w.len() - 1], 86_400.0),
        'y' => (&w[..w.len() - 1], 31_536_000.0),
        _ => (w.as_str(), 1.0),
    };
    if n == "infinity" {
        return Some(86_400.0);
    }
    n.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0).map(|v| v * unit)
}

/// The command split at top-level separators (`;`, newlines, `&&`, `||`, `|`, `&`), with quoted
/// runs left whole.
fn segments(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            cur.push(c);
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                cur.push(c);
            }
            '\\' => {
                cur.push(c);
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ';' | '\n' | '|' | '&' => {
                // `&&` and `||` are one separator; a second `|`/`&` is swallowed
                if matches!(c, '|' | '&') && chars.peek() == Some(&c) {
                    chars.next();
                }
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// Whitespace-separated words, quote-aware, with the quotes stripped.
fn words(segment: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = segment.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '\\' => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            c if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn guard(sleep: f64, repeats: u32) -> WaitGuard {
        WaitGuard::new(Limits {
            sleep_seconds: sleep,
            minutes: 15.0,
            repeats,
            turn_minutes: 30.0,
        })
    }

    #[test]
    fn reads_sleep_durations_as_written() {
        assert_eq!(sleep_seconds("sleep 30"), 30.0);
        assert_eq!(sleep_seconds("sleep 0.5"), 0.5);
        assert_eq!(sleep_seconds("sleep 5m"), 300.0);
        assert_eq!(sleep_seconds("sleep 1h"), 3600.0);
        assert_eq!(sleep_seconds("sleep 2 3"), 5.0, "operands add up");
        assert_eq!(sleep_seconds("sleep 5; sleep 7"), 12.0);
        assert_eq!(sleep_seconds("a && sleep 4 || sleep 6"), 10.0);
        assert_eq!(sleep_seconds("until curl -s x; do sleep 1; done"), 1.0);
        assert_eq!(sleep_seconds("if ready; then sleep 2; fi"), 2.0);
        assert_eq!(sleep_seconds("sleep $N"), 0.0, "not a literal duration");
        assert_eq!(sleep_seconds("echo 'sleep 30'"), 0.0, "quoted text is not a command");
        assert_eq!(sleep_seconds("grep sleep log.txt"), 0.0);
    }

    #[test]
    fn a_sleeping_turn_is_told_once() {
        let mut g = guard(30.0, 0);
        assert!(g.before_call("bash", &serde_json::json!({"command": "sleep 10"})).is_empty());
        let notes = g.before_call("bash", &serde_json::json!({"command": "sleep 25"}));
        assert_eq!(notes.len(), 1);
        assert!(notes[0].starts_with("[wait guard]"), "{}", notes[0]);
        assert!(notes[0].contains("35s"), "names the wait: {}", notes[0]);
        assert!(g.before_call("bash", &serde_json::json!({"command": "sleep 25"})).is_empty());
    }

    #[test]
    fn background_sleeps_do_not_count() {
        let mut g = guard(1.0, 0);
        let call = serde_json::json!({"command": "sleep 600", "background": true});
        assert!(g.before_call("bash", &call).is_empty());
    }

    #[test]
    fn a_repeated_call_is_told_once() {
        let mut g = guard(0.0, 3);
        let call = serde_json::json!({"command": "gh run view 1"});
        assert!(g.before_call("bash", &call).is_empty());
        assert!(g.before_call("bash", &call).is_empty());
        let notes = g.before_call("bash", &call);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("3 times"), "{}", notes[0]);
        assert!(g.before_call("bash", &call).is_empty(), "said once per streak");
        // a different call starts over
        g.before_call("bash", &serde_json::json!({"command": "ls"}));
        g.before_call("bash", &call);
        assert!(g.before_call("bash", &call).is_empty(), "streak of 2 is not a poll loop");
    }

    #[test]
    fn the_clock_notes_then_stops() {
        let mut g = guard(0.0, 0);
        let t0 = Instant::now();
        g.start_at(t0);
        assert_eq!(g.at(t0), Tick::default());
        let fifteen = t0 + Duration::from_secs(15 * 60 + 7);
        let tick = g.at(fifteen);
        assert_eq!(tick.notes.len(), 1);
        assert!(tick.notes[0].contains("15 minutes"), "{}", tick.notes[0]);
        assert!(tick.stop.is_none());
        assert!(g.at(t0 + Duration::from_secs(16 * 60)).notes.is_empty(), "not nagged");
        assert!(g.at(t0 + Duration::from_secs(29 * 60)).notes.is_empty());
        let tick = g.at(t0 + Duration::from_secs(31 * 60));
        assert!(tick.notes.is_empty());
        assert!(tick.stop.unwrap().contains("31 minutes"));
    }

    #[test]
    fn a_clock_jump_does_not_nag() {
        let mut g = WaitGuard::new(Limits { sleep_seconds: 0.0, minutes: 15.0, repeats: 0, turn_minutes: 0.0 });
        let t0 = Instant::now();
        g.start_at(t0);
        assert_eq!(g.at(t0 + Duration::from_secs(70 * 60)).notes.len(), 1);
        assert!(g.at(t0 + Duration::from_secs(71 * 60)).notes.is_empty());
    }

    #[test]
    fn the_deadline_is_the_budget_from_the_turn_s_start() {
        let mut g = WaitGuard::new(Limits { sleep_seconds: 0.0, minutes: 0.0, repeats: 0, turn_minutes: 30.0 });
        let t0 = Instant::now();
        g.start_at(t0);
        assert_eq!(g.deadline(), Some(t0 + Duration::from_secs(30 * 60)));
        g.start_at(t0 + Duration::from_secs(10));
        assert_eq!(g.deadline(), Some(t0 + Duration::from_secs(10 + 30 * 60)), "a new turn, a new deadline");
        let mut off = WaitGuard::new(Limits { sleep_seconds: 0.0, minutes: 0.0, repeats: 0, turn_minutes: 0.0 });
        off.start_at(t0);
        assert_eq!(off.deadline(), None, "no budget, no deadline");
    }

    #[test]
    fn the_clock_can_be_switched_off() {
        let mut g = WaitGuard::new(Limits { sleep_seconds: 0.0, minutes: 0.0, repeats: 0, turn_minutes: 0.0 });
        g.start();
        assert_eq!(g.at(Instant::now() + Duration::from_secs(100 * 60)), Tick::default());
    }

    #[test]
    fn config_reads_and_switches_off() {
        assert!(WaitGuard::from_config(&serde_json::json!({"waitGuard": false})).is_none());
        let g = WaitGuard::from_config(&serde_json::json!({})).unwrap();
        assert_eq!(g.limits, Limits::default());
        let g = WaitGuard::from_config(&serde_json::json!({"waitGuard": {"minutes": 5, "turnMinutes": 0, "repeats": 2}})).unwrap();
        assert_eq!(g.limits.minutes, 5.0);
        assert_eq!(g.limits.turn_minutes, 0.0);
        assert_eq!(g.limits.repeats, 2);
        assert_eq!(g.limits.sleep_seconds, 30.0, "an unset limit keeps its default");
    }
}
