//! One-line descriptions of a tool call — what the ⚙ line of a conversation says.
//!
//! The same rules every face needs: a `task` call reads as `explore · find the auth middleware`,
//! an `lsp` call as `definition · src/x.ts:12 add`, anything else as its command / path / url /
//! query / pattern. Language stays out: the caller says " · background" in its own words.
use serde_json::Value;

/// A call's description, and whether it runs in the background.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub text: String,
    pub background: bool,
}

/// The one-line description of a tool call, from its arguments.
pub fn call_summary(input: &Value) -> Summary {
    let m = input.as_object();
    // task sub-agents: `explore · find the auth middleware`
    let task = m
        .and_then(|o| o.get("description"))
        .and_then(|v| v.as_str())
        .filter(|_| m.is_some_and(|o| o.contains_key("prompt")));
    if let Some(desc) = task {
        let agent = input["agent"].as_str().unwrap_or("explore");
        let background = input["background"].as_bool() == Some(true);
        let desc: String = desc.chars().take(200).collect();
        return Summary { text: format!("{agent} · {desc}"), background };
    }
    // lsp: `definition · src/x.ts:12 add`
    if let (Some(op), Some(path)) = (input["op"].as_str(), input["path"].as_str()) {
        let mut out = format!("{op} · {path}");
        if let Some(line) = input["line"].as_u64() {
            out.push_str(&format!(":{line}"));
        }
        if let Some(sym) = input["symbol"].as_str().or_else(|| input["query"].as_str()) {
            out.push_str(&format!(" {sym}"));
        }
        return Summary { text: out, background: false };
    }
    let detail = ["command", "path", "url", "query", "pattern"]
        .iter()
        .find_map(|k| m.and_then(|o| o.get(*k)).and_then(|v| v.as_str()))
        .map(String::from)
        .unwrap_or_else(|| input.to_string());
    let d: String = detail.chars().take(4000).collect();
    Summary { text: d, background: false }
}

/// A tool result that only says the user's interrupt killed it — shown as a warning, not an
/// error (`[exit null]` is what older sessions recorded).
pub fn interrupted(output: Option<&str>) -> bool {
    output.is_some_and(|o| {
        let last = o.trim_end().lines().last().unwrap_or("");
        last == "[interrupted]" || last == "[exit null]"
    })
}

/// Fit a call into `avail` columns: its first line, cut with `…` when it is too wide, plus
/// `more` (the caller's "(N lines)" in its own language) when the call has more than one line.
pub fn fit_call(call: &str, avail: usize, more: &str) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let n = call.lines().count();
    let first = call.lines().next().unwrap_or("").trim_end();
    let more = if n > 1 { more } else { "" };
    if n <= 1 && first.width() <= avail {
        return first.to_string();
    }
    // on a very narrow screen the command may shrink to just "…": one row still wins
    let room = avail.saturating_sub(1 + more.width());
    let mut out = String::new();
    let mut w = 0;
    for c in first.chars() {
        let cw = c.width().unwrap_or(0);
        if w + cw > room {
            break;
        }
        out.push(c);
        w += cw;
    }
    if out.len() < first.len() || n > 1 {
        out.push('…');
    }
    out + more
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_task_call_names_its_agent_and_description_and_says_when_it_is_in_the_background() {
        let s = call_summary(&json!({"agent":"explore","description":"find the auth middleware","prompt":"…"}));
        assert_eq!(s.text, "explore · find the auth middleware");
        assert!(!s.background);
        let s = call_summary(&json!({"agent":"general","description":"port it","prompt":"…","background":true}));
        assert!(s.background);
        // no agent named: explore is what serve defaults to
        let s = call_summary(&json!({"description":"look","prompt":"…"}));
        assert_eq!(s.text, "explore · look");
    }

    #[test]
    fn an_lsp_call_reads_as_operation_then_location_then_symbol() {
        let s = call_summary(&json!({"op":"definition","path":"src/x.ts","line":12,"symbol":"add"}));
        assert_eq!(s.text, "definition · src/x.ts:12 add");
        let s = call_summary(&json!({"op":"hover","path":"a.rs"}));
        assert_eq!(s.text, "hover · a.rs");
    }

    #[test]
    fn anything_else_is_its_command_path_url_query_or_pattern() {
        assert_eq!(call_summary(&json!({"command":"cargo test"})).text, "cargo test");
        assert_eq!(call_summary(&json!({"path":"src/a.ts","line":3})).text, "src/a.ts", "a path wins over the rest");
        assert_eq!(call_summary(&json!({"url":"https://x.dev"})).text, "https://x.dev");
        assert_eq!(call_summary(&json!({"query":"auth"})).text, "auth");
        assert_eq!(call_summary(&json!({"pattern":"TODO"})).text, "TODO");
        assert_eq!(call_summary(&json!({"unknown":"x"})).text, json!({"unknown":"x"}).to_string());
        assert_eq!(call_summary(&Value::Null).text, "null");
    }

    #[test]
    fn only_an_interrupt_at_the_end_of_the_output_counts() {
        assert!(interrupted(Some("[interrupted]")));
        assert!(interrupted(Some("work…\n[exit null]")));
        assert!(!interrupted(Some("[interrupted]\nthen more")));
        assert!(!interrupted(Some("plain failure")));
        assert!(!interrupted(None));
    }

    #[test]
    fn a_call_is_fitted_to_its_columns_with_one_ellipsis() {
        assert_eq!(fit_call("cargo test", 40, ""), "cargo test");
        assert_eq!(fit_call("a\nb", 80, " (2 lines)"), "a… (2 lines)");
        assert_eq!(fit_call(&"x".repeat(100), 10, ""), "xxxxxxxxx…", "9 columns and the ellipsis");
        assert_eq!(fit_call("改动 一下", 9, ""), "改动 一下", "wide characters count two columns");
        assert_eq!(fit_call("改动 一下", 8, ""), "改动 一…");
        assert_eq!(fit_call("很长的中文命令", 8, ""), "很长的…", "cut on a character boundary");
    }
}
