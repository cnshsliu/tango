//! The session budget gate: a session that has spent too much stops and asks, instead of quietly
//! running up a bill the user only sees at the upstream statement.
//!
//! Why this exists: a real session on this machine spent ¥2,198.47 across two conversations, of
//! which ¥2,131.52 was plain input — the same long context re-sent on every request. The user had
//! no way to see it, no way to cap it, and no signal until the invoice. Cost control belongs to the
//! harness, not to the user's discipline.
//!
//! Two lines, both configurable, both in CNY because that is the currency the bill is paid in:
//!
//! - **warn** (default ¥50): say how much has been spent, once, and carry on.
//! - **pause** (default ¥100): stop the turn and ask — continue, compact, switch model, or stop.
//!
//! And a pre-send estimate: when one request is about to cost more than `perCallCny` (default ¥2),
//! warn before it goes out, since the only cheap moment to act is before the request.
//!
//! Headless runs (`tango task`, `--format json`, a pipe) must never block on a question nobody can
//! answer: they warn and continue unless `budgetHard` says otherwise.

use serde_json::{json, Value};

/// The configured lines, in CNY, resolved from `config.json` / CLI flags.
#[derive(Clone, Debug, PartialEq)]
pub struct Budget {
    /// warn once when the session total passes this
    pub warn_cny: f64,
    /// stop the turn and ask when the session total passes this
    pub pause_cny: f64,
    /// warn before a single request whose estimate is above this
    pub per_call_cny: f64,
    /// headless runs: `true` makes the pause line blocking too (default: warn only)
    pub hard: bool,
}

pub const DEFAULT_WARN_CNY: f64 = 50.0;
pub const DEFAULT_PAUSE_CNY: f64 = 100.0;
pub const DEFAULT_PER_CALL_CNY: f64 = 2.0;

impl Default for Budget {
    fn default() -> Self {
        Self {
            warn_cny: DEFAULT_WARN_CNY,
            pause_cny: DEFAULT_PAUSE_CNY,
            per_call_cny: DEFAULT_PER_CALL_CNY,
            hard: false,
        }
    }
}

/// Read the budget from `config.json` (`budget`: number or object) plus the CLI's `--budget`.
///
/// - `"budget": 100` sets the pause line and derives the warn line at half of it, which is what a
///   person means by "cap this session at ¥100".
/// - `"budget": {"warnCny": 30, "pauseCny": 60, "perCallCny": 1, "hard": true}` sets them
///   individually. A missing key keeps its default, so a partial object is fine.
/// - `--budget <CNY>` on the command line wins over both (the flag is the most explicit).
///
/// A zero or negative line turns that line off, which is the documented way to say "never warn".
pub fn resolve(config: &Value, cli_budget: Option<f64>) -> Budget {
    resolve_with(config, cli_budget, false)
}

/// The same, with the CLI's `--budget-hard` folded in (it wins over the config, like `--budget`).
pub fn resolve_with(config: &Value, cli_budget: Option<f64>, cli_hard: bool) -> Budget {
    let mut b = Budget::default();
    match config.get("budget") {
        Some(Value::Number(n)) => {
            if let Some(v) = n.as_f64() {
                b.pause_cny = v;
                b.warn_cny = v / 2.0;
            }
        }
        Some(Value::Object(o)) => {
            if let Some(v) = o.get("warnCny").and_then(|v| v.as_f64()) {
                b.warn_cny = v;
            }
            if let Some(v) = o.get("pauseCny").and_then(|v| v.as_f64()) {
                b.pause_cny = v;
            }
            if let Some(v) = o.get("perCallCny").and_then(|v| v.as_f64()) {
                b.per_call_cny = v;
            }
            if let Some(v) = o.get("hard").and_then(|v| v.as_bool()) {
                b.hard = v;
            }
        }
        _ => {}
    }
    if let Some(v) = cli_budget {
        b.pause_cny = v;
        b.warn_cny = v / 2.0;
    }
    if cli_hard {
        b.hard = true;
    }
    b
}

/// Whether a run can ask a question at all. The pause is a question, so it only makes sense where
/// someone can answer it: a TUI can, a one-shot run, a pipe and `tango task` cannot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interactivity {
    /// a person is there (the TUI, an interactive serve)
    Interactive,
    /// nobody can answer: warn and continue, unless `hard` asks for the stop anyway
    Headless,
}

/// Whether the pause should stop the turn, given who is on the other end.
///
/// Headless runs warn and carry on by default — an unattended run that parks forever on an
/// unanswerable dialog is worse than one that overspends, because it produces nothing at all and
/// nobody is watching. `hard` is the explicit override for a run that must stop regardless.
pub fn pause_stops(interactivity: Interactivity, b: &Budget) -> bool {
    matches!(interactivity, Interactivity::Interactive) || b.hard
}

/// Where a session stands against its lines. Computed fresh at each decision point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    /// under the warn line (or the line is off)
    Ok,
    /// past the warn line: say it once
    Warn,
    /// past the pause line: stop and ask
    Pause,
}

/// Compare a session total (CNY) with the lines. A line of 0 or less is off.
pub fn verdict(spent_cny: f64, b: &Budget) -> Verdict {
    if b.pause_cny > 0.0 && spent_cny >= b.pause_cny {
        return Verdict::Pause;
    }
    if b.warn_cny > 0.0 && spent_cny >= b.warn_cny {
        return Verdict::Warn;
    }
    Verdict::Ok
}

/// Compare a session's historical metered spend (USD) with the lines for the currently selected
/// model. Free and quota plans never warn or pause on that history; ignored means Ok as before.
pub fn verdict_for_model(
    spec: &Value,
    total_usd: f64,
    cny_rate: f64,
    budget: &Budget,
    ignored: bool,
) -> Verdict {
    if ignored || crate::modelutil::billing_kind(spec) != crate::modelutil::BillingKind::Metered {
        Verdict::Ok
    } else {
        verdict(crate::cost::usd_to_cny(total_usd, cny_rate), budget)
    }
}

/// The four answers the pause offers, as the `?choice` block the TUI renders. `compact` and
/// `model` are the two that actually make the next request cheaper; `stop` ends the turn with the
/// work where it stands.
pub fn pause_options(zh: bool) -> Value {
    json!([
        {"label": if zh {"压缩上下文后继续"} else {"Compact, then continue"}},
        {"label": if zh {"换个便宜模型继续"} else {"Switch to a cheaper model and continue"}},
        {"label": if zh {"就这样继续（本次不再提醒）"} else {"Continue anyway (do not ask again this session)"}},
        {"label": if zh {"停下，结束这一轮"} else {"Stop this turn"}},
    ])
}

/// The question the pause asks: what was spent, on what, and how big the context is — the three
/// numbers a person needs to decide. `spent`/`turn` are CNY, `context` is tokens.
pub fn pause_question(
    zh: bool,
    spent_cny: f64,
    turn_cny: f64,
    model_id: &str,
    context: u64,
    window: u64,
    b: &Budget,
) -> String {
    let pct = if window > 0 {
        (context as f64 / window as f64 * 100.0).round() as i64
    } else {
        0
    };
    if zh {
        format!(
            "会话已花 {}（暂停线 {}）· 本轮 {} · 模型 {} · 上下文 {} token（{pct}%）\n继续这一轮吗？",
            crate::cost::cny(spent_cny),
            crate::cost::cny(b.pause_cny),
            crate::cost::cny(turn_cny),
            model_id,
            context
        )
    } else {
        format!(
            "this session has spent {} (pause line {}) · this turn {} · model {} · context {} tokens ({pct}%)\ncontinue this turn?",
            crate::cost::cny(spent_cny),
            crate::cost::cny(b.pause_cny),
            crate::cost::cny(turn_cny),
            model_id,
            context
        )
    }
}

/// The one-line warning when a single request is about to cost a lot (P0-2). `estimate_cny` is the
/// pre-send estimate; `context` is the tokens about to be sent.
pub fn per_call_notice(zh: bool, estimate_cny: f64, context: u64, threshold_cny: f64) -> String {
    if zh {
        format!(
            "⚠ 这一次请求预计 {}（{} token 上下文），超过单次提醒线 {}",
            crate::cost::cny(estimate_cny),
            context,
            crate::cost::cny(threshold_cny)
        )
    } else {
        format!(
            "⚠ this request is estimated at {} ({} tokens of context), over the per-call line of {}",
            crate::cost::cny(estimate_cny),
            context,
            crate::cost::cny(threshold_cny)
        )
    }
}

/// The end-of-session bill (P0-3): calls, the four token kinds, the total, and the three most
/// expensive turns. `turns` is `(turn_index, cny, model_id, note)` as collected by the caller.
pub fn summary(zh: bool, calls: u64, usage: [u64; 4], total_cny: f64, turns: &[(u32, f64, String)]) -> String {
    let [input, output, read, write] = usage;
    let mut top: Vec<&(u32, f64, String)> = turns.iter().collect();
    top.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    top.truncate(3);
    let mut s = if zh {
        format!(
            "本轮账单：{} 次调用 · 输入 {} / 输出 {} / 缓存读 {} / 缓存写 {} · 合计 {}",
            calls,
            input,
            output,
            read,
            write,
            crate::cost::cny(total_cny)
        )
    } else {
        format!(
            "session bill: {calls} calls · input {input} / output {output} / cache read {read} / cache write {write} · total {}",
            crate::cost::cny(total_cny)
        )
    };
    if !top.is_empty() {
        s.push_str(if zh { "\n最贵的几步：" } else { "\nthe priciest steps:" });
        for (i, cny, model) in top {
            s.push_str(&format!("\n  #{i} {} · {model}", crate::cost::cny(*cny)));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pause is a question. A TUI can ask it; a one-shot run, a pipe and `tango task` cannot,
    /// and must not park forever on a dialog nobody will answer. `hard` is the override.
    #[test]
    fn headless_runs_warn_instead_of_stopping_unless_asked_to_be_hard() {
        use Interactivity::{Headless, Interactive};
        let soft = Budget::default();
        assert!(pause_stops(Interactive, &soft));
        assert!(!pause_stops(Headless, &soft), "an unattended run must not park on a question");
        let hard = Budget { hard: true, ..Budget::default() };
        assert!(pause_stops(Headless, &hard), "the explicit override");
        assert!(pause_stops(Interactive, &hard));
        // the pause line being off is a separate question from who is listening: the warn line
        // still fires, and there is nothing to stop for
        let off = Budget { pause_cny: 0.0, ..Budget::default() };
        assert_eq!(verdict(1e9, &off), Verdict::Warn);
    }

    #[test]
    fn defaults_are_the_documented_lines() {
        let b = resolve(&json!({}), None);
        assert_eq!(b.warn_cny, 50.0);
        assert_eq!(b.pause_cny, 100.0);
        assert_eq!(b.per_call_cny, 2.0);
        assert!(!b.hard);
    }

    #[test]
    fn a_bare_number_is_a_cap() {
        // "budget": 100 means "cap the session at ¥100", so warn at half
        let b = resolve(&json!({"budget": 100}), None);
        assert_eq!(b.pause_cny, 100.0);
        assert_eq!(b.warn_cny, 50.0);
    }

    #[test]
    fn an_object_sets_them_individually_and_partially() {
        let b = resolve(&json!({"budget": {"warnCny": 5, "pauseCny": 8}}), None);
        assert_eq!(b.warn_cny, 5.0);
        assert_eq!(b.pause_cny, 8.0);
        assert_eq!(b.per_call_cny, 2.0, "an unset key keeps its default");
        let b2 = resolve(&json!({"budget": {"hard": true, "perCallCny": 0.5}}), None);
        assert!(b2.hard);
        assert_eq!(b2.per_call_cny, 0.5);
        assert_eq!(b2.pause_cny, DEFAULT_PAUSE_CNY);
    }

    #[test]
    fn the_cli_flag_wins() {
        let b = resolve(&json!({"budget": 100}), Some(3.0));
        assert_eq!(b.pause_cny, 3.0);
        assert_eq!(b.warn_cny, 1.5);
    }

    #[test]
    fn verdicts_and_off_switches() {
        let b = Budget { warn_cny: 50.0, pause_cny: 100.0, per_call_cny: 2.0, hard: false };
        assert_eq!(verdict(0.0, &b), Verdict::Ok);
        assert_eq!(verdict(49.99, &b), Verdict::Ok);
        assert_eq!(verdict(50.0, &b), Verdict::Warn);
        assert_eq!(verdict(99.99, &b), Verdict::Warn);
        assert_eq!(verdict(100.0, &b), Verdict::Pause);
        assert_eq!(verdict(1e6, &b), Verdict::Pause);
        // zero or negative turns a line off (documented way to say "never")
        let off = Budget { warn_cny: 0.0, pause_cny: 0.0, per_call_cny: 2.0, hard: false };
        assert_eq!(verdict(1e9, &off), Verdict::Ok);
        // pause off, warn on: still just a warning
        let warn_only = Budget { warn_cny: 10.0, pause_cny: 0.0, per_call_cny: 2.0, hard: false };
        assert_eq!(verdict(1e6, &warn_only), Verdict::Warn);
    }

    #[test]
    fn the_model_verdict_bypasses_free_and_quota_but_not_metered_or_ignore_rules() {
        let b = Budget::default();
        let rate = 6.66;
        for kind in ["free", "quota"] {
            assert_eq!(verdict_for_model(&json!({"billing":kind}), 999.0, rate, &b, false), Verdict::Ok);
        }
        let metered = json!({"billing":"metered"});
        assert_eq!(verdict_for_model(&metered, 999.0, rate, &b, false), Verdict::Pause);
        assert_eq!(verdict_for_model(&metered, 1.0, rate, &b, false), Verdict::Ok);
        assert_eq!(verdict_for_model(&metered, 999.0, rate, &b, true), Verdict::Ok);
        let unpriced = json!({});
        assert_eq!(verdict_for_model(&unpriced, 999.0, rate, &b, false), Verdict::Pause);
    }

    #[test]
    fn the_question_carries_the_numbers_the_decision_needs() {
        let b = Budget::default();
        let q = pause_question(true, 123.45, 8.5, "apikeyfan-max/claude-opus-5-5", 304_271, 1_000_000, &b);
        assert!(q.contains("¥123.45"), "{q}");
        assert!(q.contains("¥8.50"), "{q}");
        assert!(q.contains("¥100.00"), "{q}");
        assert!(q.contains("apikeyfan-max/claude-opus-5-5"), "{q}");
        assert!(q.contains("304271"), "{q}");
        assert!(q.contains("30%"), "the context share: {q}");
        let en = pause_question(false, 1.0, 1.0, "m", 10, 100, &b);
        assert!(en.contains("10%"), "{en}");
        // no window: no divide-by-zero, no NaN in the text
        let nowin = pause_question(true, 1.0, 1.0, "m", 10, 0, &b);
        assert!(nowin.contains("0%"), "{nowin}");
        assert!(!nowin.contains("NaN"), "{nowin}");
    }

    #[test]
    fn the_per_call_notice_names_the_amount_and_the_line() {
        let n = per_call_notice(true, 6.4, 600_000, 2.0);
        assert!(n.contains("¥6.40"), "{n}");
        assert!(n.contains("¥2.00"), "{n}");
        assert!(n.contains("600000"), "{n}");
    }

    #[test]
    fn the_summary_lists_the_priciest_steps_first() {
        let turns = vec![
            (1u32, 0.5, "a".to_string()),
            (2, 9.0, "b".to_string()),
            (3, 3.0, "c".to_string()),
            (4, 7.5, "d".to_string()),
        ];
        let s = summary(true, 12, [100, 20, 5, 1], 20.0, &turns);
        assert!(s.contains("12 次调用"), "{s}");
        assert!(s.contains("¥20.00"), "{s}");
        let b_at = s.find("#2").unwrap();
        let d_at = s.find("#4").unwrap();
        let c_at = s.find("#3").unwrap();
        assert!(b_at < d_at && d_at < c_at, "priciest first: {s}");
        assert!(!s.contains("#1"), "the cheapest is not in the top three: {s}");
    }

    /// `pause_options` is indexed **positionally** by the recognition code, so the array's order
    /// is part of the contract. A `["2"]` on a serde_json array is null (string indices do not
    /// address arrays), which silently emptied the candidate list and made the answer
    /// unrecognizable — the pause then re-fired on every round despite the promise not to.
    #[test]
    fn the_option_array_is_reachable_by_position() {
        let opts = pause_options(true);
        // get(n) works; ["n"] does not (this is the trap the recognition code fell into)
        assert!(opts.get(2).is_some(), "get(2) addresses the third option");
        assert_eq!(opts.get(2).and_then(|o| o["label"].as_str()),
                   Some("就这样继续（本次不再提醒）"));
        assert!(opts["2"].is_null(), "serde_json's string index is NOT an array index");
        // every position the recognition code needs resolves
        for i in 0..4 {
            assert!(opts.get(i).and_then(|o| o["label"].as_str()).is_some(), "position {i}");
        }
        assert!(opts.get(4).is_none(), "and past the end is None, not a panic");
    }

    /// The pause's "continue anyway" option and the recognition of that answer must not drift:
    /// the label the panel shows is the text the person sends back, and a label the harness does
    /// not recognize is a dead end that pauses again on the next round.
    #[test]
    fn the_continue_option_is_recognizable_by_its_own_label() {
        // the recognition in `serve::note_budget_answer` filters the options on these words
        for zh in [true, false] {
            let opts = pause_options(zh);
            let labels: Vec<&str> = opts
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|o| o["label"].as_str())
                .collect();
            assert_eq!(labels.len(), 4);
            // the third option (compact, model, continue, stop) is the one that means
            // "keep going" — and it is the ONLY one whose label contains 不再提醒 / "do not ask
            // again", which is what the recognition keys on. The first two also contain 继续
            // (they are /compact and /model), so a looser match would swallow them.
            let expected = if zh { "就这样继续（本次不再提醒）" } else { "Continue anyway (do not ask again this session)" };
            assert_eq!(labels[2], expected, "{labels:?}");
            let distinct: Vec<&&str> = labels
                .iter()
                .filter(|l| l.contains("不再提醒") || l.contains("do not ask again"))
                .collect();
            assert_eq!(
                distinct.len(),
                1,
                "exactly one option promises to stop asking ({zh}): {labels:?}"
            );
            assert_eq!(labels[2], *distinct[0], "{labels:?}");
        }
    }

    #[test]
    fn the_options_are_four_and_localized() {
        let zh = pause_options(true);
        assert_eq!(zh.as_array().unwrap().len(), 4);
        let en = pause_options(false);
        assert_eq!(en.as_array().unwrap().len(), 4);
        assert!(en[0]["label"].as_str().unwrap().contains("Compact"));
    }
}
