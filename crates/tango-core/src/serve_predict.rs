//! Predict what the user will type next after a turn, locally: no model or network call. Rules
//! only derive replies the assistant's final message makes explicit — a closing suggestion, an
//! offer, or a clear next step. Explicit `?choice` blocks, block quotes and code (fenced or inline)
//! are ignored. `predictNext: false` in config turns it off.
use super::*;

const GO_AHEAD: &str = "Go ahead with your suggestion";
const MAX_OPTIONS: usize = 4;

fn predict_enabled(config: &Value) -> bool {
    config["predictNext"] != json!(false)
}

/// Hide inline-code spans with same-byte placeholder characters so patterns never match a quoted
/// example, while byte offsets still line up with the original text for slicing.
fn mask_inline_code(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut code = false;
    for c in s.chars() {
        if c == '`' {
            code = !code;
            for _ in 0..c.len_utf8() {
                out.push('\u{1}');
            }
        } else if code {
            for _ in 0..c.len_utf8() {
                out.push('\u{1}');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Remove fenced code, block quotes, explicit `?choice` blocks and blank-only edges; inline code
/// stays in place (masked when scanned) so an action like ``run `cargo test` `` keeps its subject.
fn clean_prose(reply: &str) -> String {
    let mut out = String::new();
    let mut fence: Option<&str> = None;
    let mut in_choice = false;
    let mut choice_labels: Vec<String> = Vec::new();
    for raw in reply.lines() {
        let start = raw.trim_start();
        if let Some(mark) = fence {
            if start.starts_with(mark) {
                fence = None;
            }
            continue;
        }
        if start.starts_with("```") || start.starts_with("~~~") {
            fence = Some(if start.starts_with("```") { "```" } else { "~~~" });
            in_choice = false;
            continue;
        }
        if start.starts_with('>') {
            continue;
        }
        if in_choice {
            let labels: Vec<&str> = choice_labels.iter().map(String::as_str).collect();
            match crate::markers::choice_step(raw, false, &labels) {
                crate::markers::Step::Option(o) => {
                    choice_labels.push(o.to_string());
                    continue;
                }
                crate::markers::Step::Skip
                | crate::markers::Step::Preview(_)
                | crate::markers::Step::Note(_)
                | crate::markers::Step::Await => continue,
                crate::markers::Step::Close => in_choice = false,
            }
        }
        let line = raw.trim();
        if crate::markers::directive_pos(line, "?choice", true).is_some() {
            in_choice = true;
            choice_labels.clear();
            continue;
        }
        if line.is_empty() {
            if !out.ends_with("\n\n") {
                out.push('\n');
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim().to_string()
}

/// An explicit question block belongs to the choice panel; do not add predicted rows around it.
fn has_explicit_choice(reply: &str) -> bool {
    let mut fence: Option<&str> = None;
    for raw in reply.lines() {
        let start = raw.trim_start();
        if let Some(mark) = fence {
            if start.starts_with(mark) {
                fence = None;
            }
            continue;
        }
        if start.starts_with("```") || start.starts_with("~~~") {
            fence = Some(if start.starts_with("```") { "```" } else { "~~~" });
            continue;
        }
        if start.starts_with('>') {
            continue;
        }
        if crate::markers::directive_pos(raw.trim(), "?choice", true).is_some() {
            return true;
        }
    }
    false
}

/// Inspect the last 300 characters of the original reply's prose, not a model prompt.
fn closing_suggestion(reply: &str) -> bool {
    let prose = clean_prose(reply);
    let prose = prose.trim_end();
    let start = prose.char_indices().rev().nth(299).map_or(0, |(i, _)| i);
    let masked = mask_inline_code(prose);
    let tail = &masked[start..];
    static SUGGEST: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    SUGGEST
        .get_or_init(|| {
            regex::Regex::new(
                r"(?i)(?:^|[\s。！？；，：、.!?:,;—])(?:[-*#_]+\s*)*(?:我(?:的)?建议(?:是)?|建议(?:是)?|\b(?:i|we)\s+(?:suggest|recommend)\b|\bi'd\s+(?:suggest|recommend)\b|\bmy suggestion is\b|\?suggest\s+)[*_:：，,\s]*[\p{L}\p{N}/`]",
            )
            .unwrap()
        })
        .is_match(tail)
}

fn trim_action(raw: &str) -> String {
    let mut s = raw.trim();
    s = s.trim_matches(|c| matches!(c, '*' | '_' | '`' | '"' | '\'' | '“' | '”' | '‘' | '’' | '「' | '」' | ' '));
    s = s.trim_start_matches(|c| matches!(c, ' ' | '，' | ',' | '：' | ':' | '—' | '-'));
    s = s.trim_end_matches(|c| {
        matches!(c, '。' | '！' | '？' | '!' | '?' | '.' | '；' | ';' | '，' | ',' | '：' | ':' | ' ' | '\t')
    });
    s = s.trim_matches(|c| matches!(c, '*' | '_' | '`' | '"' | '\'' | '“' | '”' | ' '));
    if let Some(rest) = s.strip_suffix('吗') {
        s = rest.trim_end_matches(['。', '？', '?', ' ']);
    }
    s.replace('`', "")
}

fn sentence_ranges(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        let end = match ch {
            '。' | '！' | '？' | '!' | '?' | '；' | ';' | '，' | ',' => Some(idx + ch.len_utf8()),
            '.' => {
                let next = s[idx + 1..].chars().next();
                if next.is_none() || next.is_some_and(|c| c.is_whitespace()) { Some(idx + 1) } else { None }
            }
            _ => None,
        };
        if let Some(e) = end {
            if !s[start..e].trim().is_empty() {
                out.push((start, e));
            }
            start = e;
        }
    }
    if start < s.len() && !s[start..].trim().is_empty() {
        out.push((start, s.len()));
    }
    out
}

/// Byte offset past leading markdown bullets/emphasis/list numbers on a sentence.
fn strip_leading_decor(s: &str) -> usize {
    let mut i = 0usize;
    loop {
        let rest = &s[i..];
        let trimmed = rest.trim_start();
        i += rest.len() - trimmed.len();
        if i >= s.len() {
            break;
        }
        let rest = &s[i..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            let after = &rest[digits..];
            let skip = if after.starts_with(". ") || after.starts_with(") ") {
                Some(2)
            } else if after.starts_with('、') {
                Some('、'.len_utf8())
            } else {
                None
            };
            if let Some(n) = skip {
                i += digits + n;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        if matches!(ch, '*' | '#' | '_' | '•' | '·' | '-' | '>') {
            i += ch.len_utf8();
            continue;
        }
        break;
    }
    i
}

fn zh_offer() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"要不要我|是否要我|需要我|要不要|要我").unwrap())
}

fn en_offer() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(?:would you like me to|do you want me to|want me to|shall i|should i|may i|can i)\b",
        )
        .unwrap()
    })
}

fn zh_next() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"^(?:下一步|接下来|随后|接着|然后)(?:是|可以|需要|要|就)?[\s:：，,-]*").unwrap())
}

fn en_next() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"(?i)^(?:next\s+steps?|next|then|after that)(?:\s+is)?[\s:：,-]+").unwrap())
}

fn zh_action() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"^(?:先)?(?:运行|跑|执行|补|添加|加|写|检查|更新|重新|提交|推送|修改|修复|查看|读|打开|删|移除|整理|验证|确认|审查|安装|构建|部署|合并|清理|格式化|保存|记录|创建)")
            .unwrap()
    })
}

fn en_action() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^(?:re-?run|run|execute|add|write|check|update|commit|push|fix|remove|delete|review|verify|test|try|inspect|read|open|build|create|make|install|clean|format|lint|deploy|merge|squash|amend|rebase)\b",
        )
        .unwrap()
    })
}

fn mentions_test(s: &str) -> bool {
    if s.contains("测试") || s.contains("验证") {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| matches!(w, "test" | "tests" | "testing" | "tested" | "verify" | "verification"))
}

fn looks_completed(action: &str) -> bool {
    let t = action.trim();
    if t.starts_with('已') || t.contains("已经") {
        return true;
    }
    if t.ends_with("完成")
        || t.ends_with("通过")
        || t.ends_with("失败")
        || t.ends_with("成功")
        || t.ends_with("好了")
        || t.ends_with('了')
    {
        return true;
    }
    if t.contains('了') && !t.contains("了解") {
        return true;
    }
    if t.starts_with("我") || t.starts_with("他") || t.starts_with("她") || t.starts_with("它") || t.starts_with("这") || t.starts_with("那") {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    let first = lower.split_whitespace().next().unwrap_or("");
    matches!(
        first,
        "i" | "we" | "it" | "they" | "he" | "she" | "this" | "that" | "there" | "already" | "done"
            | "completed" | "finished" | "passed" | "failed" | "ran" | "was" | "were" | "is" | "are"
    )
}

fn yes_reply(action: &str, zh: bool) -> String {
    if action.is_empty() {
        return if zh { "好的".to_string() } else { "Yes, please".to_string() };
    }
    if zh {
        format!("好，{action}")
    } else {
        let lower = if let Some(c) = action.chars().next().filter(char::is_ascii_uppercase) {
            let rest = &action[1..];
            if rest.chars().next().is_some_and(|n| n.is_ascii_lowercase()) {
                format!("{}{}", c.to_ascii_lowercase(), rest)
            } else {
                action.to_string()
            }
        } else {
            action.to_string()
        };
        format!("Yes, {lower}")
    }
}

fn offer_reply(orig: &str, masked: &str) -> Option<String> {
    let off = strip_leading_decor(masked);
    let m = masked[off..].trim_start();
    let lead = masked[off..].len() - m.len();
    let o = &orig[off + lead..];
    if m.is_empty() {
        return None;
    }
    for r in zh_offer().find_iter(m) {
        let before = &m[..r.start()];
        if before.chars().rev().next().is_some_and(|c| matches!(c, '不' | '无' | '没' | '别' | '勿')) {
            continue;
        }
        let matched = r.as_str();
        if matched == "要我"
            && before.chars().rev().next().is_some_and(|c| c.is_alphabetic())
        {
            continue;
        }
        let action = trim_action(&o[r.end()..]);
        if action.starts_with('不') || action.starts_with("别") || action.starts_with("not ") {
            continue;
        }
        return Some(yes_reply(&action, true));
    }
    for r in en_offer().find_iter(m) {
        let before = m[..r.start()].trim_end();
        let prev = before
            .rsplit(|c: char| !c.is_alphanumeric())
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(prev.as_str(), "what" | "when" | "where" | "why" | "how" | "which" | "who" | "that" | "if") {
            continue;
        }
        let action = trim_action(&o[r.end()..]);
        let lower_action = action.to_ascii_lowercase();
        if lower_action.starts_with("not ") || lower_action.starts_with("don't ") {
            continue;
        }
        return Some(yes_reply(&action, false));
    }
    None
}

fn next_step_action(orig: &str, masked: &str) -> Option<String> {
    let off = strip_leading_decor(masked);
    let m = masked[off..].trim_start();
    let lead = masked[off..].len() - m.len();
    let o = &orig[off + lead..];
    if m.is_empty() {
        return None;
    }
    let start = if let Some(r) = zh_next().find(m) {
        r.end()
    } else if let Some(r) = en_next().find(m) {
        r.end()
    } else {
        // A bare imperative ("Run the tests") or general advice ("You can run…") is not
        // necessarily a reply the user wants to send. Only an explicit next-step cue earns
        // an action row; otherwise a routine closing summary would always grow filler.
        return None;
    };
    let action = trim_action(&o[start.min(o.len())..]);
    if action.is_empty() || looks_completed(&action) {
        return None;
    }
    if !(zh_action().is_match(&action) || en_action().is_match(&action) || mentions_test(&action)) {
        return None;
    }
    Some(action)
}

fn is_next_heading(masked_line: &str) -> bool {
    let t = masked_line
        .trim()
        .trim_end_matches([':', '：'])
        .trim()
        .to_lowercase();
    matches!(
        t.as_str(),
        "next step" | "next steps" | "next" | "todo" | "remaining" | "remaining steps"
            | "下一步" | "接下来的步骤" | "后续步骤" | "待办"
    )
}

fn list_item(orig: &str, masked: &str) -> Option<String> {
    let o = orig.trim_start();
    let m = masked.trim_start();
    if crate::markers::option_label(o).is_some() {
        let off = strip_leading_decor(o);
        return Some(trim_action(&o[off..]));
    }
    for p in ["- ", "* ", "• ", "· "] {
        if m.starts_with(p) {
            let rest = &o[p.len()..];
            let off = strip_leading_decor(rest);
            return Some(trim_action(&rest[off..]));
        }
    }
    None
}

fn push_option(out: &mut Vec<String>, option: impl Into<String>) {
    if out.len() >= MAX_OPTIONS {
        return;
    }
    let raw = option.into();
    let cleaned = raw.trim();
    if cleaned.is_empty() {
        return;
    }
    push_option_uncapped(out, crate::jsstr::take16(cleaned, 80));
}

fn push_option_uncapped(out: &mut Vec<String>, option: impl Into<String>) {
    let raw = option.into();
    let cleaned = raw.trim();
    if cleaned.is_empty() {
        return;
    }
    let key = crate::markers::option_key(cleaned);
    if key.is_empty() || out.iter().any(|o| crate::markers::option_key(o) == key) {
        return;
    }
    out.push(cleaned.to_string());
}

/// Question-sized ranges: unlike `sentence_ranges`, commas do not split an "A，还是 B？" ask.
fn question_ranges(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        let end = match ch {
            '。' | '！' | '？' | '!' | '?' => Some(idx + ch.len_utf8()),
            '.' => {
                let next = s[idx + 1..].chars().next();
                if next.is_none() || next.is_some_and(|c| c.is_whitespace()) { Some(idx + 1) } else { None }
            }
            _ => None,
        };
        if let Some(e) = end {
            if !s[start..e].trim().is_empty() {
                out.push((start, e));
            }
            start = e;
        }
    }
    if start < s.len() && !s[start..].trim().is_empty() {
        out.push((start, s.len()));
    }
    out
}

fn zh_question_prefix() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"^(?:要不要我|是否要我|需要我|要我|要不要|是否|需要|我应该|应该|你想|你是想|你|我|是)\s*").unwrap()
    })
}

fn en_question_prefix() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^(?:would you like me to|do you want me to|want me to|shall i|should i|may i|can i|do you want to|would you like to|should we|shall we)\s+",
        )
        .unwrap()
    })
}

/// An explicit multi-branch question ("A 还是 B？", "Should I A or B?") becomes one full
/// sendable reply per branch. Statements without a question/offer cue stay silent.
fn branch_from_question(orig: &str, masked: &str) -> Vec<String> {
    let off = strip_leading_decor(masked);
    let m = masked[off..].trim_start();
    let lead = masked[off..].len() - m.len();
    let o = &orig[off + lead..];
    if m.is_empty() {
        return Vec::new();
    }
    let asks = m.trim_end().ends_with('?')
        || m.trim_end().ends_with('？')
        || zh_offer().is_match(m)
        || en_offer().is_match(m);
    if !asks {
        return Vec::new();
    }
    let zh_sep = regex::Regex::new(r"还是|或者").unwrap();
    let en_sep = regex::Regex::new(r"(?i)\bor\b").unwrap();
    let (zh, sep) = if zh_sep.is_match(m) {
        (true, regex::Regex::new(r"还是|或者|，|,|、").unwrap())
    } else if en_sep.is_match(m) {
        (false, regex::Regex::new(r"(?i)\bor\b|,").unwrap())
    } else {
        return Vec::new();
    };
    let prefix = if zh { zh_question_prefix() } else { en_question_prefix() };
    let skip = prefix.find(m).map(|r| r.end()).unwrap_or(0);
    let body_m = &m[skip..];
    let body_o = &o[skip..];
    let mut bounds = vec![0usize];
    for r in sep.find_iter(body_m) {
        bounds.push(r.start());
        bounds.push(r.end());
    }
    bounds.push(body_m.len());
    let mut out = Vec::new();
    for pair in bounds.chunks_exact(2) {
        let (s, e) = (pair[0], pair[1]);
        if s >= e {
            continue;
        }
        let action = trim_action(&body_o[s..e]);
        if action.is_empty() || looks_completed(&action) {
            continue;
        }
        out.push(yes_reply(&action, zh));
    }
    if out.len() < 2 {
        return Vec::new();
    }
    out
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

fn is_choice_question(masked: &str) -> bool {
    let t = masked.trim();
    if !(t.ends_with('?') || t.ends_with('？')) {
        return false;
    }
    t.contains('哪')
        || t.contains('选')
        || t.contains("还是")
        || t.contains("或者")
        || regex::Regex::new(r"(?i)\b(?:which|or)\b").unwrap().is_match(t)
}

fn explicit_branch_options(prose: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in prose.lines() {
        let masked = mask_inline_code(line);
        for (s, e) in question_ranges(&masked) {
            for reply in branch_from_question(&line[s..e], &masked[s..e]) {
                push_option_uncapped(&mut out, reply);
            }
        }
    }
    if !out.is_empty() {
        return out;
    }
    let lines: Vec<&str> = prose.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        let masked = mask_inline_code(line);
        if !is_choice_question(&masked) {
            continue;
        }
        let mut items = Vec::new();
        for raw in lines.iter().skip(i + 1) {
            let item_line = raw.trim();
            if item_line.is_empty() {
                break;
            }
            let item_masked = mask_inline_code(item_line);
            match list_item(item_line, &item_masked) {
                Some(item) => items.push(item),
                None => break,
            }
        }
        if items.len() >= 2 {
            for item in items {
                let action = trim_action(&item);
                if action.is_empty() || looks_completed(&action) {
                    continue;
                }
                push_option_uncapped(&mut out, yes_reply(&action, has_cjk(&action)));
            }
        }
    }
    out
}

fn local_options(reply: &str) -> Vec<String> {
    if has_explicit_choice(reply) {
        return Vec::new();
    }
    let prose = clean_prose(reply);
    if prose.is_empty() {
        return Vec::new();
    }
    let branches = explicit_branch_options(&prose);
    if !branches.is_empty() {
        return branches;
    }
    let mut out = Vec::new();
    if closing_suggestion(reply) {
        push_option(&mut out, GO_AHEAD);
    }
    let mut list_next = false;
    for raw_line in prose.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            list_next = false;
            continue;
        }
        let masked_line = mask_inline_code(line);
        if is_next_heading(&masked_line) {
            list_next = true;
            continue;
        }
        if list_next {
            if let Some(item) = list_item(line, &masked_line) {
                push_option(&mut out, item);
                continue;
            }
            list_next = false;
        }
        for (s, e) in sentence_ranges(&masked_line) {
            let ms = &masked_line[s..e];
            let os = &line[s..e];
            if let Some(reply) = offer_reply(os, ms) {
                push_option(&mut out, reply);
                continue;
            }
            if let Some(action) = next_step_action(os, ms) {
                push_option(&mut out, action);
            }
        }
        if out.len() >= MAX_OPTIONS {
            break;
        }
    }
    out
}

impl Serve {
    /// Local only: derive replies from the assistant's final text without any model request.
    pub(super) fn predict(&self) {
        if !predict_enabled(&self.config.lock().unwrap()) {
            return;
        }
        let all = self.st().messages();
        let Some(last) = all.iter().rev().find(|m| m["role"] == "assistant") else {
            return;
        };
        let reply: String = last["content"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|b| b["type"] == "text")
                    .map(|b| b["text"].as_str().unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        let reply = crate::jsstr::trim(&reply);
        if reply.is_empty() {
            return;
        }
        let options = local_options(reply);
        if options.is_empty() {
            return;
        }
        self.out
            .send(json!({"type": "predict", "options": options}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_controls_prediction() {
        assert!(predict_enabled(&json!({})));
        assert!(predict_enabled(&json!({"predictNext": true})));
        assert!(!predict_enabled(&json!({"predictNext": false})));
    }

    #[test]
    fn closing_suggestion_pins_approval_without_padding() {
        assert_eq!(local_options("检查完成。**我建议**先跑一次回归测试。"), [GO_AHEAD]);
        assert_eq!(local_options("我的建议是：先试一下。"), [GO_AHEAD]);
        assert_eq!(local_options("建议先跑测试。"), [GO_AHEAD]);
        assert_eq!(local_options("I recommend running the tests."), [GO_AHEAD]);
        assert_eq!(local_options("?suggest 先跑测试"), [GO_AHEAD]);
        assert!(closing_suggestion(&format!("{}。**我建议**先补测试。", "分析".repeat(800))));
        assert!(!closing_suggestion(&format!("我建议先跑测试。{}", "结果".repeat(180))));
    }

    #[test]
    fn quotes_code_and_inline_examples_ignored() {
        assert!(local_options("> 我建议先跑测试\n> 下一步运行测试").is_empty());
        assert!(local_options("```\n下一步运行测试\nShall I run the tests?\n```").is_empty());
        assert!(local_options("说明：`我建议先跑测试`。").is_empty());
        assert!(local_options("说明：`下一步运行测试`。").is_empty());
        assert!(local_options("说明：`Shall I run the tests?`").is_empty());
        assert!(!closing_suggestion("我不建议修改。\n> 我建议删除\n```\n我建议执行\n```"));
        assert!(!closing_suggestion("说明：`我建议...` 是触发词。"));
    }

    #[test]
    fn explicit_choice_is_left_to_the_choice_panel() {
        assert!(local_options("选哪个？\n?choice\n1. 提交\n2. 再看看").is_empty());
        assert!(local_options("修复了吗？\n?choice\n1. 现在就改\n2. 先看测试").is_empty());
        // a ?choice quoted in code is not a directive
        assert_eq!(local_options("```\n?choice\n1. a\n```\n下一步：运行测试。"), ["运行测试"]);
    }

    #[test]
    fn offers_become_direct_acceptances() {
        assert_eq!(local_options("要不要我顺手补个回归测试？"), ["好，顺手补个回归测试"]);
        assert_eq!(local_options("需要我跑一下测试吗？"), ["好，跑一下测试"]);
        assert_eq!(local_options("Shall I run the tests?"), ["Yes, run the tests"]);
        assert_eq!(local_options("Want me to update the docs?"), ["Yes, update the docs"]);
        assert_eq!(local_options("What should I do?"), Vec::<String>::new());
    }

    #[test]
    fn clear_next_steps_are_extracted() {
        assert_eq!(local_options("下一步：运行回归测试。"), ["运行回归测试"]);
        assert_eq!(local_options("接下来先跑测试。"), ["先跑测试"]);
        assert_eq!(local_options("检查完成。\n下一步先跑测试。"), ["先跑测试"]);
        assert_eq!(local_options("Next step: run `cargo test`"), ["run cargo test"]);
        assert_eq!(
            local_options("Next steps:\n- Run the tests\n- Update documentation"),
            ["Run the tests", "Update documentation"]
        );
    }

    #[test]
    fn no_cue_means_no_options() {
        assert!(local_options("").is_empty());
        assert!(local_options("好的。").is_empty());
        assert!(local_options("已完成，测试全部通过。").is_empty());
        assert!(local_options("I ran the tests and they all passed.").is_empty());
    }

    #[test]
    fn plain_imperatives_and_general_advice_do_not_fill_the_panel() {
        // A finished turn is allowed to have no predicted reply. These are descriptions or
        // general advice, not an explicit next-step cue, and must not become filler rows.
        assert!(local_options("Run the tests before committing.").is_empty());
        assert!(local_options("You can run the tests to verify.").is_empty());
        assert!(local_options("Please review the release page.").is_empty());
        assert!(local_options("检查完成，需要运行测试。").is_empty());
        assert!(local_options("你可以再检查一下发布页。").is_empty());
        assert_eq!(local_options("Next step: run the tests"), ["run the tests"]);
        assert_eq!(local_options("下一步：检查发布页。"), ["检查发布页"]);
    }

    #[test]
    fn recaps_of_finished_work_are_not_next_steps() {
        // Real false positives from a closing recap turn: the action verb leads a heading or
        // list item whose body reports what already happened. None is something to do next.
        assert!(local_options("**验证**：").is_empty());
        assert!(local_options("验证：`tango-guard docs-check` 通过（docs coverage ok），已提交 `9aa1adf9` 并推送到 `origin/main`。").is_empty());
        assert!(
            local_options("提交**：两个 commit 都已在 `origin/main` 上——`ec23b343` 和 `9aa1adf9`。").is_empty()
        );
        assert!(local_options("确认无误：").is_empty());
        // The colon-headed form is still a next step when its body names the action.
        assert_eq!(local_options("下一步：验证一下测试。"), ["验证一下测试"]);
    }

    #[test]
    fn explicit_multi_branch_questions_offer_every_branch_as_a_full_reply() {
        assert_eq!(
            local_options("要我现在接着做 P1，还是先起栈把 E2E 跑一遍验收 P0?"),
            ["好，现在接着做 P1", "好，先起栈把 E2E 跑一遍验收 P0"]
        );
        assert_eq!(
            local_options("接着做 P1，还是先跑 E2E？"),
            ["好，接着做 P1", "好，先跑 E2E"]
        );
        assert_eq!(
            local_options("Should I run the tests or update the docs?"),
            ["Yes, run the tests", "Yes, update the docs"]
        );
        assert_eq!(
            local_options("要我补 A，补 B，还是补 C？"),
            ["好，补 A", "好，补 B", "好，补 C"]
        );
    }

    #[test]
    fn explicit_branches_are_not_capped_at_four() {
        assert_eq!(
            local_options("要我补 A，补 B，补 C，补 D，还是补 E？"),
            ["好，补 A", "好，补 B", "好，补 C", "好，补 D", "好，补 E"]
        );
    }

    #[test]
    fn numbered_alternatives_under_a_question_are_all_offered() {
        assert_eq!(
            local_options("选哪个？\n1. 提交\n2. 再看看"),
            ["好，提交", "好，再看看"]
        );
        assert_eq!(
            local_options("Which one?\n1. Commit\n2. Wait"),
            ["Yes, commit", "Yes, wait"]
        );
    }

    #[test]
    fn statements_without_a_question_do_not_become_branch_filler() {
        assert!(local_options("你可以运行测试或者更新文档。").is_empty());
        assert!(local_options("You can run the tests or update the docs.").is_empty());
        assert!(local_options("已完成，测试全部通过。").is_empty());
    }

    #[test]
    fn options_are_capped_and_deduplicated() {
        let reply = "要不要我补 A？\n要不要我补 B？\n要不要我补 C？\n要不要我补 D？\n要不要我补 E？";
        assert_eq!(local_options(reply), ["好，补 A", "好，补 B", "好，补 C", "好，补 D"]);
        assert_eq!(local_options("下一步：运行测试。\n运行测试。"), ["运行测试"]);
    }
}

