//! The chat's protocol markers: `?choice`, `?todos`, `?suggest`, `?done`.
//!
//! A model's reply is prose plus these markers, and every face that shows a conversation has to
//! read them the same way — the TUI today, a desktop client tomorrow. What lives here is the
//! grammar only: where a directive sits in a line, what an option label is, which labels are
//! noise or a repeat, which lines belong to a `?todos` block. Whether a panel opens, what a line
//! looks like, and where a click goes stay with the face.

/// The junk a `?done` may wear at its edges: punctuation, emphasis, a bullet, a tick.
pub fn is_done_decoration(c: char) -> bool {
    c.is_whitespace()
        || matches!(c,
            '`' | '*' | '_' | '~' | '(' | ')' | '（' | '）' | '[' | ']' | '<' | '>' | '|'
                | '-' | '—' | '–' | '•' | '·' | '#' | '+' | '=' | '✓' | '✔' | '✅'
                | '：' | ':' | '。' | '、' | ',' | '，' | ';' | '；' | '!' | '！' | '?' | '？' | '.'
                | '"' | '“' | '”' | '\'' | '’')
}

/// Where a `?done` verdict sits in a line — looser than "alone on its line", stricter than
/// "anywhere". The marker must CLOSE the line (nothing after it but decoration), so the
/// common shapes all count: `?done`, `✓ ?done`, `- **?done**`, `已加回归测试 ?done`.
/// A marker in the middle of a sentence is the model talking *about* the marker
/// (`按 ?done 标记处理`, `我不需要输出 ?done 才对`) and retires nothing. Inside inline backticks
/// it is code. The fenced-code case is the caller's: it already skips ``` blocks.
pub fn done_marker_at(line: &str) -> Option<usize> {
    let marker = "?done";
    let mut last = None;
    let mut from = 0usize;
    while let Some(at) = line[from..].find(marker) {
        let at = from + at;
        let in_code = line[..at].chars().filter(|&c| c == '`').count() % 2 == 1;
        if !in_code && line[at + marker.len()..].chars().all(is_done_decoration) {
            last = Some(at);
        }
        from = at + marker.len();
    }
    last
}

/// Where a protocol marker is a *directive* rather than prose mentioning it.
/// Two rules kill the mis-parsed fragments: a marker inside inline backticks is code, not a
/// directive; and the block markers (?choice / ?todos / ?done) stand alone on their line —
/// anything after them on the same line means the model was talking *about* the marker.
/// ?suggest keeps its inline form (the suggestion text follows it on the same line).
pub fn directive_pos(line: &str, marker: &str, block: bool) -> Option<usize> {
    let mut in_code = false;
    let mut pos = 0usize;
    while let Some(at) = line[pos..].find(marker) {
        let at = pos + at;
        // backtick span state up to this occurrence
        in_code = line[..at].chars().filter(|&c| c == '`').count() % 2 == 1;
        let rest = line[at + marker.len()..].trim();
        if !in_code && (!block || rest.is_empty()) {
            return Some(at);
        }
        pos = at + marker.len();
    }
    None
}

/// "1. text" / "1、text" / "1) text" → Some("text")
pub fn option_label(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let after = &t[digits..];
    after
        .strip_prefix(". ")
        .or_else(|| after.strip_prefix("、"))
        .or_else(|| after.strip_prefix(") "))
        .map(str::trim)
        .filter(|rest| !rest.is_empty())
}

/// Does this option label give the user anything to choose? A label with no letter in it
/// — a bare number, punctuation, an arrow — is noise the model left between the real
/// options (`4. 1`, `5. 2`), not a choice.
pub fn option_says_something(label: &str) -> bool {
    label.chars().any(|c| c.is_alphabetic())
}

/// What makes two option labels the same choice: letters only, case and whitespace and
/// emphasis ignored, so `**现在就改**` repeats `现在就改`.
pub fn option_key(label: &str) -> String {
    label
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '*' && *c != '`')
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// One option read out of a `?choice` block: its label, and the indented line under it that
/// annotates it (what choosing it does), when the model wrote one.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChoiceOption {
    pub label: String,
    pub note: Option<String>,
}

/// What one line inside an open `?choice` block is.
#[derive(Debug, Clone, PartialEq)]
pub enum Step<'a> {
    /// `1. text` — a choice; `skipped` stays false
    Option(&'a str),
    /// `1. 2` or a repeat of an option already read: the model's noise between the real
    /// options. The indented line under it is noise's annotation and is skipped too
    Skip,
    /// `| text` — a line of the preview shown under the options
    Preview(&'a str),
    /// an indented line under the option above: its note
    Note(&'a str),
    /// the block has no options yet and this line is neither: swallowed (the model opened
    /// the block and its first line is prose)
    Await,
    /// the block is over — this line belongs to the conversation again
    Close,
}

/// Read one line of an open `?choice` block.
///
/// `skipped` is whether the previous option line was dropped by [`Step::Skip`]; `labels` are
/// the options read so far, for the repeat check.
pub fn choice_step<'a>(line: &'a str, skipped: bool, labels: &[&str]) -> Step<'a> {
    if let Some(rest) = option_label(line) {
        let duplicate = labels.iter().any(|l| option_key(l) == option_key(rest));
        return if !option_says_something(rest) || duplicate {
            Step::Skip
        } else {
            Step::Option(rest)
        };
    }
    if let Some(rest) = line.strip_prefix("| ") {
        return Step::Preview(rest);
    }
    let indented = !skipped && (line.starts_with("   ") || line.starts_with('\t'));
    if indented && !labels.is_empty() {
        return Step::Note(line.trim());
    }
    if labels.is_empty() {
        // marker seen but nothing to choose yet — keep scanning
        return Step::Await;
    }
    Step::Close
}

/// The items of a `?todos` directive at `lines[i]`: one per following line, until a blank line,
/// another marker, or the end. Bullets (`- `, `* `) and numbers (`1. `, `1) `) are stripped.
/// Returns the items and the index the block ends at (the first line not taken).
pub fn todos_items<'a>(lines: &'a [&'a str], i: usize) -> (Vec<&'a str>, usize) {
    let mut items: Vec<&str> = Vec::new();
    let mut j = i + 1;
    while j < lines.len() {
        let l = lines[j].trim();
        if l.is_empty()
            || directive_pos(l, "?choice", true).is_some()
            || directive_pos(l, "?suggest", false).is_some()
            || directive_pos(l, "?todos", true).is_some()
            || directive_pos(l, "?done", true).is_some()
        {
            break;
        }
        let mut text = l;
        if let Some(r) = text.strip_prefix("- ").or_else(|| text.strip_prefix("* ")) {
            text = r;
        } else {
            let digits: String = text.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                let rest = &text[digits.len()..];
                if rest.starts_with(". ") || rest.starts_with(") ") {
                    text = &rest[2..];
                }
            }
        }
        let text = text.trim();
        if !text.is_empty() {
            items.push(text);
        }
        j += 1;
    }
    (items, j)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_done_verdict_closes_its_line_and_wears_any_decoration() {
        for line in [
            "?done",
            "  ?done  ",
            "✓ ?done",
            "- ?done",
            "1. ?done",
            "**?done**",
            "已修复并补了测试 ?done",
            "登录页改完了 ?done。",
            "?done?done",
        ] {
            assert!(done_marker_at(line).is_some(), "{line}");
        }
        for line in [
            "按 ?done 标记处理",
            "我不需要输出 ?done 才对",
            "?done 表示任务完成",
            "the marker is `?done` in your prompt",
            "",
            "?dont",
        ] {
            assert!(done_marker_at(line).is_none(), "{line}");
        }
    }

    use super::*;
    use Step::{Await, Close, Note, Option, Preview, Skip};

    #[test]
    fn a_marker_is_a_directive_only_where_it_is_meant_as_one() {
        assert_eq!(directive_pos("?done", "?done", true), Some(0));
        assert_eq!(directive_pos("  ?choice", "?choice", true), Some(2), "leading spaces are fine");
        assert_eq!(directive_pos("?done 完成", "?done", true), None, "a block marker with words after it is prose about it");
        assert_eq!(directive_pos("完成。?done", "?done", true), Some(9), "words before it stay in the line");
        assert_eq!(directive_pos("?todos 三件事", "?todos", true), None);
        assert_eq!(directive_pos("看 `?done` 的样子", "?done", true), None, "inline code is not a directive");
        assert_eq!(directive_pos("`a` ?done", "?done", true), Some(4), "a closed code span does not count");
        // ?suggest is inline by design: the suggestion follows it on the same line
        assert_eq!(directive_pos("note ?suggest upgrade", "?suggest", false), Some(5), "a byte offset into the line");
        assert_eq!(directive_pos("`?suggest` 只是名字", "?suggest", false), None);
    }

    #[test]
    fn option_labels_take_the_three_numberings_and_nothing_else() {
        assert_eq!(option_label("1. ship it"), Some("ship it"));
        assert_eq!(option_label("2、马上改"), Some("马上改"));
        assert_eq!(option_label("3) later"), Some("later"));
        assert_eq!(option_label("  4. indented"), Some("indented"));
        assert_eq!(option_label("1. "), None, "an empty option is no option");
        assert_eq!(option_label("1.ship"), None, "no space, no label");
        assert_eq!(option_label("plain text"), None);
    }

    #[test]
    fn a_label_without_letters_is_noise_and_repeats_are_dropped() {
        assert!(!option_says_something("1"), "a bare number");
        assert!(!option_says_something("→"));
        assert!(option_says_something("修 bug"));
        assert_eq!(option_key("**现在就改**"), option_key("现在就改"));
        assert_eq!(option_key("Ship It"), option_key("shipit"));
    }

    #[test]
    fn a_choice_block_reads_options_previews_notes_and_stops_at_prose() {
        let labels: Vec<&str> = vec![];
        assert_eq!(choice_step("1. ship it", false, &labels), Option("ship it"));
        assert_eq!(choice_step("2. 2", false, &[]), Skip, "noise between the real options");
        assert_eq!(choice_step("4. 修 bug", false, &["修 bug"]), Skip, "a repeat");
        assert_eq!(choice_step("| a preview line", false, &["x"]), Preview("a preview line"));
        assert_eq!(choice_step("   what it does", false, &["x"]), Note("what it does"));
        assert_eq!(choice_step("\ttabbed note", false, &["x"]), Note("tabbed note"));
        assert_eq!(
            choice_step("   under a skipped option", true, &["x"]),
            Close,
            "an indent under a skipped option is not a note: the block is over"
        );
        assert_eq!(choice_step("some prose", false, &[]), Await, "nothing to choose yet: still open");
        assert_eq!(choice_step("some prose", false, &["x"]), Close, "the first real line closes it");
    }

    #[test]
    fn todos_items_take_bullets_and_numbers_until_a_blank_line_or_another_marker() {
        let lines = [
            "?todos",
            "- 修冷启动挂起",
            "2. 补回归测试",
            "* 查 decode 变慢",
            "",
            "- 不是这一块的",
        ];
        let (items, next) = todos_items(&lines, 0);
        assert_eq!(items, ["修冷启动挂起", "补回归测试", "查 decode 变慢"]);
        assert_eq!(next, 4, "the blank line ends the block");

        let lines = ["?todos", "一件事", "?done"];
        let (items, next) = todos_items(&lines, 0);
        assert_eq!(items, ["一件事"]);
        assert_eq!(next, 2, "another marker ends the block");

        let lines = ["?todos", "a", "`?done` 是标记名", "b"];
        let (items, next) = todos_items(&lines, 0);
        assert_eq!(items, ["a", "`?done` 是标记名", "b"], "a marker in code is prose, not an end");
        assert_eq!(next, 4);

        let (items, next) = todos_items(&["?todos"], 0);
        assert!(items.is_empty(), "no items, nothing to add");
        assert_eq!(next, 1);
    }
}
