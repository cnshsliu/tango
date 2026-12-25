//! The chat's protocol markers: `?choice`, `?todos`, `?suggest`, `?done`.
//!
//! A model's reply is prose plus these markers, and every face that shows a conversation has to
//! read them the same way — the TUI today, a desktop client tomorrow. What lives here is the
//! grammar only: where a directive sits in a line, what an option label is, which labels are
//! noise or a repeat, which lines belong to a `?todos` block. Whether a panel opens, what a line
//! looks like, and where a click goes stay with the face.

use serde_json::{json, Value};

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
    let mut pos = 0usize;
    while let Some(at) = line[pos..].find(marker) {
        let at = pos + at;
        // backtick span state up to this occurrence
        let in_code = line[..at].chars().filter(|&c| c == '`').count() % 2 == 1;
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

/// Build the `?choice` block for a question the *harness* asks (the budget gate), from the same
/// pieces a model writes by hand: a question line, then `?choice`, then `| preview` lines, then
/// the numbered options.
///
/// `options` is an array of `{"label": …, "note": …}`; a missing or empty `note` is left out. The
/// block is built here, next to the grammar that reads it, so the two cannot drift: a harness
/// question is rendered by the TUI through exactly the same parser as the model's.
///
/// The preview lines carry the numbers the decision needs (what was spent, on what) — the caller
/// passes them already formatted.
pub fn choice_block(question: &str, options: &serde_json::Value) -> String {
    let mut out = String::new();
    out.push_str(question.trim_end());
    out.push_str("\n\n?choice\n");
    let mut n = 0usize;
    for o in options.as_array().map(|a| a.as_slice()).unwrap_or(&[]).iter() {
        let label = o["label"].as_str().unwrap_or("").trim();
        if label.is_empty() {
            continue;
        }
        n += 1;
        out.push_str(&format!("{n}. {label}\n"));
        if let Some(note) = o["note"].as_str().filter(|n| !n.trim().is_empty()) {
            out.push_str(&format!("   {}\n", note.trim()));
        }
    }
    out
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
            || directive_pos(l, "?prune", true).is_some()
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

/// The row numbers of a `?prune` directive at `lines[i]`: one per following line, read the same
/// way [`todos_items`] reads a `?todos` block (bullets and list numbers stripped, stopping at a
/// blank line, another marker, or the end), then reduced to the leading integer of each line.
///
/// `?prune` is how the model retires to-do rows it judged finished or moot during the work —
/// `/todo update` asks for it by number, because a number refers to a row the person can see,
/// while the row's text can drift (edited, truncated, or duplicated). A line with no number is
/// skipped rather than guessed at.
pub fn prune_items(lines: &[&str], i: usize) -> (Vec<usize>, usize) {
    let (items, j) = todos_items(lines, i);
    let mut out: Vec<usize> = Vec::new();
    for text in items {
        let digits: String = text.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<usize>() {
            if n >= 1 && !out.contains(&n) {
                out.push(n);
            }
        }
    }
    (out, j)
}

/// Drop the real `?choice` blocks (the marker line, its `| preview` lines, the numbered options
/// and the indented notes under them) from an assistant's text, keeping the question above each
/// block and every line of ordinary prose. This is the *outgoing* projection: the session file
/// and the replay keep the text as the model wrote it, but a model that keeps seeing its own
/// options starts answering them again — and the person already answered. A `?choice` inside a
/// fenced code block, inline code, or with words after it on the line is prose and stays.
pub fn strip_choice_blocks(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    let mut fence: Option<char> = None;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        if let Some(f) = fence {
            if trimmed.starts_with(f) && trimmed.trim_end().chars().all(|c| c == f || c.is_whitespace()) {
                fence = None;
            }
            out.push(line);
            i += 1;
            continue;
        }
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = trimmed.chars().next();
            out.push(line);
            i += 1;
            continue;
        }
        if directive_pos(line, "?choice", true).is_none() {
            out.push(line);
            i += 1;
            continue;
        }
        // the marker line itself goes; read the block under it with the chat's own grammar
        let mut labels: Vec<&str> = Vec::new();
        let mut skipped = false;
        let mut end = i + 1;
        while end < lines.len() {
            match choice_step(lines[end], skipped, &labels) {
                Step::Option(l) => {
                    labels.push(l);
                    skipped = false;
                }
                Step::Skip => skipped = true,
                Step::Preview(_) | Step::Note(_) => skipped = false,
                Step::Await => {}
                Step::Close => break,
            }
            end += 1;
        }
        // nothing the grammar reads: the line was not a block after all, keep it
        if labels.is_empty() {
            out.push(line);
            i += 1;
            continue;
        }
        // blank lines between the question and the marker belong to the block's padding
        let mut keep = out.len();
        while keep > 0 && out[keep - 1].trim().is_empty() {
            keep -= 1;
        }
        out.truncate(keep);
        if end < lines.len() && !lines[end].trim().is_empty() {
            // a line of prose closed the block; leave one blank between it and the question
            out.push("");
        }
        i = end;
    }
    out.join("\n").trim_end().to_string()
}

/// The history a model is sent: [`strip_choice_blocks`] over every assistant text block. Nothing
/// in the session changes; the caller builds this fresh for each request.
pub fn for_model(messages: &[Value]) -> Vec<Value> {
    messages
        .iter()
        .map(|m| {
            if m["role"] != "assistant" {
                return m.clone();
            }
            let Some(blocks) = m["content"].as_array() else {
                return m.clone();
            };
            if !blocks.iter().any(|b| b["type"] == "text") {
                return m.clone();
            }
            let mut m = m.clone();
            m["content"] = Value::Array(
                blocks
                    .iter()
                    .map(|b| {
                        if b["type"] == "text" {
                            if let Some(t) = b["text"].as_str() {
                                let cleaned = strip_choice_blocks(t);
                                if cleaned != t {
                                    let mut b = b.clone();
                                    b["text"] = json!(cleaned);
                                    return b;
                                }
                            }
                        }
                        b.clone()
                    })
                    .collect(),
            );
            m
        })
        .collect()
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

    /// `?prune` is a block of row numbers, and it is a distinct directive from `?todos`:
    /// one adds rows, the other retires them.
    #[test]
    fn a_prune_block_reads_row_numbers_and_skips_noise() {
        let lines = ["?prune", "2", "- 5", "3.", "not a number", "7"];
        let (nums, next) = prune_items(&lines, 0);
        assert_eq!(nums, [2, 5, 3, 7], "the text line is skipped, not guessed at");
        assert_eq!(next, lines.len());

        // a blank line or another marker ends it
        let lines = ["?prune", "1", "2", "", "?todos", "新事项"];
        let (nums, next) = prune_items(&lines, 0);
        assert_eq!(nums, [1, 2]);
        assert_eq!(next, 3, "the blank line closes the block");

        // duplicates collapse: the same row cannot be removed twice
        let (nums, _) = prune_items(&["?prune", "4", "4"], 0);
        assert_eq!(nums, [4]);

        // and a `?prune` mentioned mid-sentence is prose about the marker, not a directive
        assert_eq!(directive_pos("我用 ?prune 标记了这些", "?prune", true), None);
        assert_eq!(directive_pos("?prune 2 和 5", "?prune", true), None);
        assert_eq!(directive_pos("?prune", "?prune", true), Some(0));
    }

    /// A `?todos` block followed by a `?prune` block must not swallow the prune lines as items.
    #[test]
    fn a_todos_block_stops_where_a_prune_block_starts() {
        let lines = ["?todos", "补测试", "查缓存", "?prune", "1", "2"];
        let (items, next) = todos_items(&lines, 0);
        assert_eq!(items, ["补测试", "查缓存"], "the prune marker ends the todos block");
        assert_eq!(next, 3);
        let (nums, _) = prune_items(&lines, next);
        assert_eq!(nums, [1, 2]);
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

#[cfg(test)]
mod choice_block_tests {
    use super::*;
    use serde_json::json;

    /// The whole point of building the block here: what the harness writes is what the chat's
    /// own grammar reads back — options, labels and notes included.
    #[test]
    fn a_built_block_parses_back_as_the_same_options() {
        let options = json!([
            {"label": "压缩上下文后继续", "note": "保留最近 20K 原文，其余摘要"},
            {"label": "换个便宜模型继续"},
            {"label": "就这样继续（本次不再提醒）"},
            {"label": "停下，结束这一轮"},
        ]);
        let block = choice_block("会话已花 ¥123.45，继续吗？", &options);
        let lines: Vec<&str> = block.lines().collect();
        // the question comes first, then the marker alone on its line
        assert_eq!(lines[0], "会话已花 ¥123.45，继续吗？");
        let at = lines.iter().position(|l| *l == "?choice").expect("the marker line");
        assert_eq!(at, 2, "question, blank, marker: {lines:?}");
        // walk the block with the real reader
        let mut labels: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut skipped = false;
        let mut i = at + 1;
        while i < lines.len() {
            let known: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
            match choice_step(lines[i], skipped, &known) {
                Step::Option(l) => {
                    labels.push(l.to_string());
                    skipped = false;
                }
                Step::Note(n) => {
                    notes.push(n.to_string());
                    skipped = false;
                }
                Step::Close => break,
                _ => {}
            }
            i += 1;
        }
        assert_eq!(
            labels,
            ["压缩上下文后继续", "换个便宜模型继续", "就这样继续（本次不再提醒）", "停下，结束这一轮"]
        );
        assert_eq!(notes, ["保留最近 20K 原文，其余摘要"], "only the option with a note has one");
    }

    #[test]
    fn an_option_without_a_note_writes_no_indented_line() {
        let block = choice_block("q", &json!([{"label": "a"}, {"label": "b", "note": ""}]));
        assert_eq!(block, "q\n\n?choice\n1. a\n2. b\n");
    }

    #[test]
    fn empty_labels_are_dropped_rather_than_numbered() {
        // a blank label would read as a stray numbered line in the panel
        let block = choice_block("q", &json!([{"label": "a"}, {"label": "  "}, {"label": "b"}]));
        assert_eq!(block, "q\n\n?choice\n1. a\n2. b\n");
    }

    #[test]
    fn a_non_array_of_options_still_writes_a_valid_empty_block() {
        // never panic on a shape the caller did not mean
        let block = choice_block("q", &json!(null));
        assert_eq!(block, "q\n\n?choice\n");
    }
}

#[cfg(test)]
mod strip_choice_tests {
    use super::*;
    use serde_json::json;

    /// A block the model wrote (or the harness's budget gate wrote) loses its marker, its
    /// preview lines, its options and the notes under them — the question above stays.
    #[test]
    fn a_real_block_is_removed_and_the_question_kept() {
        let text = "我先看了两个方案。\n\n要不要恢复依赖？\n\n?choice\n| 恢复依赖 (3) · 跳过 (12)\n1. 恢复依赖\n   跑 pnpm install，锁文件会更新\n2. 跳过，先跑单测\n3. 跳过，先跑单测\n\n后面的话。";
        let out = strip_choice_blocks(text);
        assert_eq!(out, "我先看了两个方案。\n\n要不要恢复依赖？\n\n后面的话。", "{out}");
        assert!(!out.contains("?choice"));
        assert!(!out.contains("恢复依赖 (3)"));
        assert!(!out.contains("1. 恢复依赖"));
        assert!(!out.contains("锁文件会更新"));
    }

    /// The harness's own budget block reads the same way.
    #[test]
    fn the_budget_block_strips_to_its_question() {
        let options = json!([
            {"label": "压缩上下文后继续", "note": "保留最近 20K 原文，其余摘要"},
            {"label": "换个便宜模型继续"},
            {"label": "就这样继续（本次不再提醒）"},
            {"label": "停下，结束这一轮"},
        ]);
        let block = choice_block("会话已花 ¥133.00，继续吗？", &options);
        assert_eq!(strip_choice_blocks(&block), "会话已花 ¥133.00，继续吗？");
        // and the session text (the very string built here) is untouched by the projection
        assert!(block.contains("?choice"));
        assert!(block.contains("1. 压缩上下文后继续"));
    }

    /// A block at the very end with no prose after it keeps no trailing blank lines.
    #[test]
    fn a_trailing_block_leaves_no_dangling_blank_lines() {
        let text = "选哪个？\n\n?choice\n1. a\n2. b\n3. c\n";
        assert_eq!(strip_choice_blocks(text), "选哪个？");
    }

    /// Things that only look like a choice are prose and stay byte for byte.
    #[test]
    fn code_and_prose_about_the_marker_are_left_alone() {
        let fenced = "看这段：\n\n```\n?choice\n1. a\n2. b\n```\n\n就这样。";
        assert_eq!(strip_choice_blocks(fenced), fenced, "a fenced block is code");
        let tilde = "~~~md\n?choice\n1. a\n~~~";
        assert_eq!(strip_choice_blocks(tilde), tilde);
        for prose in [
            "用 `?choice` 表示选择",
            "`?choice`",
            "?choice 这个标记表示选择",
            "?choice\n\nnothing numbered follows, just prose.",
            "前文\n\n?choice\n\n1.ship\n\n后文",
        ] {
            assert_eq!(strip_choice_blocks(prose), prose, "prose stays: {prose}");
        }
    }

    /// A block closed by prose, then another block after it, both go.
    #[test]
    fn several_blocks_in_one_reply_are_all_removed() {
        let text = "第一问？\n\n?choice\n1. 是\n2. 否\n好，下一个。\n\n第二问？\n?choice\n| x\n1. 甲\n2. 乙\n收尾。";
        let out = strip_choice_blocks(text);
        assert_eq!(out, "第一问？\n\n好，下一个。\n\n第二问？\n\n收尾。", "{out}");
    }

    /// Only assistant text is projected: user text and thinking blocks, tool calls are untouched.
    #[test]
    fn for_model_touches_only_assistant_text() {
        let msgs = vec![
            json!({"role":"user","content":[{"type":"text","text":"?choice\n1. a"}]}),
            json!({"role":"assistant","content":[
                {"type":"thinking","text":"?choice\n1. a"},
                {"type":"text","text":"要试吗？\n\n?choice\n1. 要\n   会跑测试\n2. 不要"},
                {"type":"tool_call","id":"c1","name":"bash","input":{"command":"?choice\n1. a"}}
            ]}),
            json!({"role":"user","content":[{"type":"tool_result","toolCallId":"c1","content":[{"type":"text","text":"?choice\n1. a"}]}]}),
        ];
        let out = for_model(&msgs);
        assert_eq!(out[0], msgs[0], "user text stays");
        assert_eq!(out[1]["content"][0], msgs[1]["content"][0], "thinking stays");
        assert_eq!(out[1]["content"][1]["text"], json!("要试吗？"));
        assert_eq!(out[1]["content"][2], msgs[1]["content"][2], "tool calls stay");
        assert_eq!(out[2], msgs[2], "tool results stay");
        assert_eq!(msgs[1]["content"][1]["text"].as_str().unwrap().contains("?choice\n1. 要"), true, "the input is not mutated");
    }
}
