//! The wait guard: a turn that is waiting instead of working gets told so, and a turn that has
//! run too long stops on its own terms.
//!
//! Some stalls cannot be caught by a test: a poll of a CI queue, a service that never comes up,
//! a proxy that hangs. They look like progress from the inside — every round trip succeeds, the
//! model keeps saying "checking again" — while the turn sits in `sleep` for half an hour and the
//! person who asked is watching a spinner. The model cannot see the wall clock; the harness can.
//!
//! Four things are counted per turn, each with a note that names the wait and the way out:
//! foreground `sleep` (cumulative seconds asked for in `bash`), a command that polls something
//! outside the turn (a CI run, a PR's checks — a loop around a probe and a `sleep`), the same
//! tool call repeated in a row, and plain wall-clock time. The wall clock also has a stop: past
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
    deadline_override: Option<Instant>,
    slept: f64,
    slept_said: bool,
    last: Option<String>,
    streak: u32,
    repeat_said: bool,
    poll_said: bool,
    /// The test/build family that has been failing in a row, and how many times: a loop
    /// that reruns the slowest layer without changing the method
    failing: Option<(String, u32)>,
    next_mark: f64,
}

impl WaitGuard {
    pub fn new(limits: Limits) -> Self {
        WaitGuard {
            limits,
            start: Instant::now(),
            deadline_override: None,
            slept: 0.0,
            slept_said: false,
            last: None,
            streak: 0,
            repeat_said: false,
            poll_said: false,
            failing: None,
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
        self.start = self.deadline_override
            .map(|end| end - Duration::from_secs_f64(self.limits.turn_minutes * 60.0))
            .unwrap_or(now);
        self.slept = 0.0;
        self.slept_said = false;
        self.last = None;
        self.streak = 0;
        self.repeat_said = false;
        self.poll_said = false;
        self.failing = None;
        self.next_mark = self.limits.minutes;
    }

    /// Set the start of the current turn so the tool watchdog shares the scheduled task deadline.
    pub fn align_deadline(&mut self, deadline: Instant) {
        if self.limits.turn_minutes > 0.0 {
            self.deadline_override = Some(deadline);
            self.start = deadline - Duration::from_secs_f64(self.limits.turn_minutes * 60.0);
        }
    }

    /// The configured turn-wide stop budget in minutes; 0 disables it.
    pub fn turn_minutes(&self) -> f64 {
        self.limits.turn_minutes
    }

    /// Set the same turn-wide budget for a scheduled task's cooperative timeout.
    pub fn set_turn_minutes(&mut self, minutes: f64) {
        if minutes.is_finite() && (0.0..=1440.0).contains(&minutes) {
            self.limits.turn_minutes = minutes;
        }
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
        let foreground = name == "bash" && input["background"] != Value::Bool(true);
        // A command that waits for something outside the turn: a CI run, a PR's checks. One
        // call, so the repeat detector never sees it, and a loop's `sleep 30` is counted once
        // by the sleep detector — yet this is the shape that held turns for 45 minutes
        // ("for i in $(seq 1 26); do gh api …/actions/runs…; sleep 30; done", `timeout: 2400`).
        let outside_poll = foreground
            && self.limits.sleep_seconds > 0.0
            && !self.poll_said
            && is_outside_poll(input["command"].as_str().unwrap_or(""));
        if outside_poll {
            self.poll_said = true;
            notes.push(
                "[wait guard] This command waits for something outside the turn (a CI run, a \
                 merge, a check). Its result is not a precondition of the next step: push, then \
                 end the turn or move on — look the result up once, in a later turn, when it is \
                 in. Waiting for it here only holds the turn (a push to main is not gated on CI; \
                 a PR merge or a release is, and that wait belongs to whoever merges, in their \
                 own turn)."
                    .to_string(),
            );
        }
        if foreground {
            self.slept += sleep_seconds(input["command"].as_str().unwrap_or(""));
            // the count still accrues, but a CI wait has been named already: no second note
            if self.limits.sleep_seconds > 0.0
                && !self.slept_said
                && !self.poll_said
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

    /// A tool call has returned. `failed`: it ended in an error (a non-zero exit for bash).
    /// Counts the test/build family it belongs to when it fails, clears on success; at
    /// [`FAIL_STREAK`] failures in a row the model is told to stop and change method — the
    /// same test rerun after an unchanged guess is the shape of a turn that spends half an
    /// hour in the slowest layer. Then again every [`FAIL_REMIND`], because the note rides on a
    /// tool result and one reading is not guaranteed.
    pub fn after_call(&mut self, name: &str, input: &Value, failed: bool) -> Vec<String> {
        if name != "bash" {
            return Vec::new();
        }
        // not a test or a build: it does not count either way
        let Some(family) = family(input["command"].as_str().unwrap_or("")) else {
            return Vec::new();
        };
        if !failed {
            self.failing = None;
            return Vec::new();
        }
        let n = match self.failing.as_mut() {
            Some((f, n)) if f == &family => {
                *n += 1;
                *n
            }
            Some((f, n)) => {
                // another family: the streak starts over — a different command is a different
                // guess, not the same one again
                *f = family.clone();
                *n = 1;
                1
            }
            None => {
                self.failing = Some((family.clone(), 1));
                1
            }
        };
        if n == FAIL_STREAK || (n > FAIL_STREAK && (n - FAIL_STREAK) % FAIL_REMIND == 0) {
            return vec![format!(
                "[wait guard] `{family}` has failed {n} times in a row. Rerunning the same test \
                 after an unchanged guess is not debugging: stop and change method — (1) shrink \
                 to the smallest reproduction (one test, one request, one file), (2) write the \
                 hypotheses down and rule them out one at a time, each with the cheapest check, \
                 (3) check the observation itself: does the test/log/probe you are reading \
                 actually run, and would it show a success too? Only then run the full suite."
            )];
        }
        Vec::new()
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

/// Failures of one test/build family in a row before the model is told to change method.
pub const FAIL_STREAK: u32 = 4;
/// And again every this many, after that.
pub const FAIL_REMIND: u32 = 2;

/// The test or build family a shell command belongs to: `cargo test`, `go test`, `npm test`
/// / `npm run test`, `node test/…`, `pytest` / `python -m pytest`, `vitest`, `jest`,
/// `make test`, and the builds (`cargo build`, `go build`, `npm run build`). Keyed on the
/// command's own words (a heredoc body and quoted text are data), so a loop that reruns
/// "the same test" with a changed path or flag is still the same family. None when the
/// command is neither: a failing `ls` is not a debugging loop.
pub fn family(command: &str) -> Option<String> {
    let c = strip_heredocs(command).to_ascii_lowercase();
    // the first segment that names a runner: `cd x && cargo test` is the test, not the cd
    let mut found = None;
    for seg in segments(&c) {
        let w = words(&seg);
    let w: Vec<&str> = w.iter().map(String::as_str).collect();
    let at = |i: usize| w.get(i).copied();
    // the runner may be reached through `cd x;` (first segment is the cd), env assignments,
    // `time`, `NO_PROXY=… cargo test`
    let mut i = 0;
    while i < w.len()
        && (w[i].contains('=') || matches!(w[i], "time" | "env" | "nohup" | "timeout"))
    {
        if w[i] == "env" || w[i] == "timeout" || w[i] == "nohup" {
            // `env VAR=x cmd`, `timeout 60 cmd`: skip the assignments/number that follow
            i += 1;
            while i < w.len() && (w[i].contains('=') || w[i].chars().all(|c| c.is_ascii_digit())) {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
        let fam = match (at(i), at(i + 1), at(i + 2)) {
        (Some("cargo"), Some("test" | "bench" | "check" | "clippy"), _) => Some("cargo test"),
        (Some("cargo"), Some("build"), _) => Some("cargo build"),
        (Some("go"), Some("test"), _) => Some("go test"),
        (Some("go"), Some("build" | "vet"), _) => Some("go build"),
        (Some("npm"), Some("test"), _) => Some("npm test"),
        (Some("npm"), Some("run"), Some("test" | "test:" | "build" | "build:")) => Some("npm test"),
        (Some("npm"), Some("run"), Some(t)) if t.starts_with("test:") => Some("npm test"),
        (Some("pnpm" | "yarn" | "bun"), Some("test"), _) => Some("npm test"),
        (Some("pnpm" | "yarn" | "bun"), Some("run"), Some("test")) => Some("npm test"),
        (Some("node"), Some(t), _) if t.starts_with("test/") || t.starts_with("tests/") || t.ends_with(".test.") || t.ends_with("_test.") => Some("node test"),
        (Some("pytest"), _, _) => Some("pytest"),
        (Some("python" | "python3" | "py"), Some("-m"), Some("pytest")) => Some("pytest"),
        (Some("vitest" | "jest" | "mocha"), _, _) => Some("js test"),
        (Some("make"), Some("test" | "check" | "build"), _) => Some("make test"),
            (Some("npx"), Some("vitest" | "jest"), _) => Some("js test"),
            _ => None,
        };
        if let Some(f) = fam {
            found = Some(f.to_string());
            break;
        }
    }
    found
}

/// Does a shell command wait on something outside the turn? A probe of a CI run or a PR's
/// checks, in a loop or followed by a `sleep` — the shape of "wait for CI" as a model writes
/// it. The probe: `gh run …`, `gh pr checks`, `gh pr view`, `gh pr merge`, `actions/runs`,
/// `check-runs`, `actions/jobs`. A bare `gh run view` after the fact is a lookup, not a wait,
/// unless it is repeated in a loop or followed by a sleep; `gh run watch` waits on its own.
pub fn is_outside_poll(command: &str) -> bool {
    // only the shell's own words count: a heredoc body (a script written into a file) and
    // quoted text are data, not commands — `cat > test.rs <<'EOF' … "gh run watch 1" … EOF`
    // writes a string, it does not wait on a run
    let c = strip_heredocs(command);
    let probe = c.contains("gh run ")
        || c.contains("gh pr checks")
        || c.contains("gh pr view")
        || c.contains("gh pr merge")
        || c.contains("actions/runs")
        || c.contains("check-runs")
        || c.contains("actions/jobs");
    if !probe {
        return false;
    }
    let waits = c.contains("run watch")
        || c.contains("--watch")
        || c.contains("while ")
        || c.contains("until ")
        || c.contains("do ")
        || c.contains("sleep ");
    if !waits {
        return false;
    }
    // the wait must be in the shell, not in a quoted string inside it: look at the words
    // outside quotes, segment by segment
    let mut shell = String::new();
    for seg in segments(&c) {
        shell.push_str(&bare_words(&seg).join(" "));
        shell.push('\n');
    }
    let sh = shell.to_ascii_lowercase();
    sh.contains("run watch")
        || sh.contains("--watch")
        || sh.starts_with("while ")
        || sh.contains("\nwhile ")
        || sh.starts_with("until ")
        || sh.contains("\nuntil ")
        || sh.contains(" do ")
        || sh.ends_with(" do")
        || sh.contains("\ndo ")
        || sh.contains(" sleep ")
        || sh.starts_with("sleep ")
        || sh.contains("\nsleep ")
        || sh.contains("; sleep")
        || sh.contains("&& sleep")
}

/// The command with every heredoc body (`<<TAG … TAG`, `<<-TAG`, `<<'TAG'`) removed.
fn strip_heredocs(command: &str) -> String {
    let mut out = String::new();
    let mut lines = command.lines().peekable();
    while let Some(line) = lines.next() {
        out.push_str(line);
        out.push('\n');
        if let Some(tag) = heredoc_tag(line) {
            // the body runs until a line that is exactly the tag
            for body in lines.by_ref() {
                if body.trim() == tag {
                    break;
                }
            }
        }
    }
    out
}

/// The tag of a heredoc started on this line, if any: `<<EOF`, `<<-EOF`, `<<'EOF'`, `<<"EOF"`.
fn heredoc_tag(line: &str) -> Option<String> {
    let mut rest = line;
    while let Some(i) = rest.find("<<") {
        let after = &rest[i + 2..];
        let after = after.strip_prefix('-').unwrap_or(after);
        let mut chars = after.chars();
        let quote = chars.next()?;
        let tag: String = if quote == '\'' || quote == '"' {
            chars.take_while(|c| *c != quote).collect()
        } else {
            chars.take_while(|c| c.is_alphanumeric() || *c == '_').collect()
        };
        if !tag.is_empty() {
            return Some(tag);
        }
        rest = after;
    }
    None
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

/// The words of `segment` that stand outside quotes: quoted text is data (an argument, a
/// string in a script), not a command, and is dropped whole.
fn bare_words(segment: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = segment.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            '\\' => {
                cur.push(c);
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
    fn a_ci_wait_is_recognised_and_a_lookup_is_not() {
        // the real shapes from the session log
        assert!(is_outside_poll("cd chat; for i in $(seq 1 26); do out=$(timeout 60 gh api \"repos/x/actions/runs?branch=main\" --jq '.workflow_runs[0].status'); echo $out; [ \"$out\" = completed ] && break; sleep 30; done"));
        assert!(is_outside_poll("cd web; id=$(gh api repos/x/actions/runs --jq '.workflow_runs[0].id'); sleep 20; for i in $(seq 1 27); do gh api repos/x/actions/jobs/$id; sleep 20; done"));
        assert!(is_outside_poll("gh run watch 48379421550 -R cnshsliu/tango"));
        assert!(is_outside_poll("gh run list --watch"));
        assert!(is_outside_poll("until gh pr checks 7 2>/dev/null | grep -q pass; do sleep 10; done"));
        assert!(is_outside_poll("cd x; for i in 1 2 3; do gh pr view 2 >/dev/null; sleep 5; done"));
        // data, not a command: a heredoc body and quoted text do not count
        assert!(!is_outside_poll("cat > test.rs <<'EOF'\nlet c = \"gh run watch 1\"; sleep 30;\nEOF\ncargo test"), "a heredoc is a file being written");
        assert!(!is_outside_poll("echo \"gh run watch 1; sleep 30\" > notes.txt"));
        assert!(!is_outside_poll("python3 - <<'PY'\ns=\"for i in $(seq 3); do gh api actions/runs/1; sleep 20; done\"\nprint(s)\nPY"));
        // a heredoc elsewhere does not hide a real wait after it
        assert!(is_outside_poll("cat > x.sh <<'EOF'\nfoo\nEOF\ngh run watch 5"));
        // a lookup: one call, in and out — not a wait
        assert!(!is_outside_poll("gh run list --limit 3"));
        assert!(!is_outside_poll("gh run view 48373972638 --log-failed | tail -20"));
        assert!(!is_outside_poll("gh pr view 2 --json commits"));
        assert!(!is_outside_poll("cargo test -p tango-core"));
    }

    #[test]
    fn a_ci_wait_is_told_once_and_first() {
        let mut g = guard(30.0, 3);
        let call = serde_json::json!({"command": "for i in $(seq 1 20); do gh api repos/x/actions/runs/1; sleep 30; done", "timeout": 900});
        let notes = g.before_call("bash", &call);
        assert_eq!(notes.len(), 1, "on the first call, before the wait happens: {notes:?}");
        assert!(notes[0].contains("not a precondition"), "{}", notes[0]);
        assert!(notes[0].contains("push, then"), "{}", notes[0]);
        assert!(g.before_call("bash", &call).is_empty(), "said once");
    }

    #[test]
    fn families_are_recognised_by_their_runner() {
        for (cmd, fam) in [
            ("cargo test -p tango-core --lib", "cargo test"),
            ("cd tui && cargo test --locked", "cargo test"),
            ("NO_PROXY=x cargo test", "cargo test"),
            ("timeout 300 cargo test -p x", "cargo test"),
            ("cargo build --release", "cargo build"),
            ("go test ./server/... -count=1", "go test"),
            ("go build -tags postgres ./...", "go build"),
            ("cd chat; go vet ./...", "go build"),
            ("npm test", "npm test"),
            ("npm run test:e2e", "npm test"),
            ("pnpm test", "npm test"),
            ("bun run test", "npm test"),
            ("node test/e2e-ai.mjs", "node test"),
            ("node tests/foo.test.mjs", "node test"),
            ("npx vitest run", "js test"),
            ("pytest -k foo", "pytest"),
            ("python3 -m pytest tests/", "pytest"),
            ("make test", "make test"),
            ("make build", "make test"),
        ] {
            assert_eq!(family(cmd).as_deref(), Some(fam), "{cmd}");
        }
        for cmd in [
            "ls", "cat foo.rs", "git push", "echo hi",
            "cargo doc",
            "go fmt ./...", "npm install", "node -e 'console.log(1)'",
            "python3 patch.py", "make deploy",
        ] {
            assert!(family(cmd).is_none(), "{cmd} is neither a test nor a build");
        }
        // data is not a command: a heredoc body naming a test is a file being written
        assert!(family("cat > x.sh <<'EOF'\ncargo test\nEOF\necho done").is_none());
    }

    #[test]
    fn a_failing_family_is_told_to_change_method() {
        let mut g = guard(0.0, 0);
        let call = serde_json::json!({"command": "cargo test -p tango-core --test serve_goal"});
        for n in 1..FAIL_STREAK {
            assert!(g.after_call("bash", &call, true).is_empty(), "the {n}th failure is still a guess");
        }
        let notes = g.after_call("bash", &call, true);
        assert_eq!(notes.len(), 1, "the {}th is a loop", FAIL_STREAK);
        assert!(notes[0].starts_with("[wait guard] `cargo test` has failed 4 times"), "{}", notes[0]);
        assert!(notes[0].contains("smallest reproduction"), "{}", notes[0]);
        assert!(notes[0].contains("hypotheses"), "{}", notes[0]);
        assert!(notes[0].contains("observation itself"), "{}", notes[0]);
        // the same family with a changed flag is still the same loop; reminded, not every time
        let other = serde_json::json!({"command": "cargo test --lib waitguard"});
        assert!(g.after_call("bash", &other, true).is_empty());
        let notes = g.after_call("bash", &other, true);
        assert_eq!(notes.len(), 1, "reminded at 6");
        assert!(notes[0].contains("6 times"));
        // a success clears it
        g.after_call("bash", &other, false);
        for _ in 1..FAIL_STREAK {
            assert!(g.after_call("bash", &call, true).is_empty());
        }
        assert_eq!(g.after_call("bash", &call, true).len(), 1);
    }

    #[test]
    fn only_the_failing_family_counts_and_other_calls_do_not_reset_it() {
        let mut g = guard(0.0, 0);
        let test = serde_json::json!({"command": "go test ./..."});
        let read = serde_json::json!({"path": "x.go"});
        for n in 1..FAIL_STREAK {
            g.after_call("bash", &test, true);
            // reads in between are not the loop and do not break it
            g.after_call("read", &read, false);
            g.after_call("bash", &serde_json::json!({"command": "sed -n 1,5p x.go"}), false);
            let _ = n;
        }
        assert_eq!(g.after_call("bash", &test, true).len(), 1);
        // another family starts its own streak
        let build = serde_json::json!({"command": "cargo build"});
        assert!(g.after_call("bash", &build, true).is_empty(), "the streak is the family's");
        // a failed non-family command (a typo) is not a debugging loop
        let mut g2 = guard(0.0, 0);
        let ls = serde_json::json!({"command": "ls nowhere"});
        for _ in 0..10 {
            assert!(g2.after_call("bash", &ls, true).is_empty());
        }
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
    fn task_deadline_survives_prompt_hooks() {
        let mut guard = WaitGuard::new(Limits::default());
        let deadline = Instant::now() + Duration::from_secs(60);
        guard.align_deadline(deadline);
        guard.start_at(deadline - Duration::from_secs(50));
        assert_eq!(guard.deadline(), Some(deadline));
        assert!(guard.at(deadline).stop.is_some());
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
