use super::*;

/// Recognize a pasted image: terminals drop a clipboard image to a temp file and paste
/// its path (e.g. `/var/folders/…/orca-paste-….png`). A single-line paste that names an
/// existing image file becomes an attachment chip instead of raw path text.
/// Fuzzy @file search over repo paths: `query`'s characters must appear in order (case-insensitive).
/// Ranked: substring of the file name, then subsequence of the file name, then of the whole path;
/// shorter paths first within a rank. At most 12.
pub(super) fn fuzzy_files(query: &str, files: &[String]) -> Vec<String> {
    if query.is_empty() {
        return Vec::new();
    }
    let q = query.to_lowercase();
    let subseq = |hay: &str| {
        let mut it = hay.chars();
        q.chars().all(|c| it.any(|h| h == c))
    };
    let mut hits: Vec<(u8, usize, &String)> = files
        .iter()
        .filter_map(|f| {
            let lower = f.to_lowercase();
            let name = lower.rsplit('/').next().unwrap_or(&lower);
            let rank = if name.contains(&q) {
                0
            } else if subseq(name) {
                1
            } else if subseq(&lower) {
                2
            } else {
                return None;
            };
            Some((rank, f.len(), f))
        })
        .collect();
    hits.sort();
    hits.into_iter()
        .take(12)
        .map(|(_, _, f)| f.clone())
        .collect()
}

pub(super) fn image_path_from_paste(text: &str) -> Option<String> {
    let t = text.trim();
    if t.is_empty() || t.contains('\n') {
        return None;
    }
    // drag-and-drop from some file managers wraps the path in quotes
    let t = t.trim_matches(|c| c == '\'' || c == '"');
    let lower = t.to_lowercase();
    if ![".png", ".jpg", ".jpeg", ".gif", ".webp"]
        .iter()
        .any(|ext| lower.ends_with(ext))
    {
        return None;
    }
    let expanded = if let Some(rest) = t.strip_prefix("~/") {
        match std::env::var("HOME") {
            Ok(home) => format!("{home}/{rest}"),
            Err(_) => t.to_string(),
        }
    } else {
        t.to_string()
    };
    Path::new(&expanded).is_file().then_some(expanded)
}

/// A submission that starts with an existing file or directory path (pasted or dragged in,
/// so it begins with `/`, `~/` or a quote) is a prompt about that file, not a slash
/// command. Known commands always win. Returns the resolved path, whether it is a
/// directory, and the text after it. Paths with spaces work quoted, backslash-escaped
/// (drag and drop) or bare: the longest existing prefix of the first line wins.
pub(super) fn leading_path(text: &str) -> Option<(String, bool, String)> {
    let t = text.trim_start();
    let word = t.split_whitespace().next().unwrap_or("").to_lowercase();
    if word == ":q"
        || SLASH
            .iter()
            .any(|(c, _, _)| c.split(' ').next() == Some(word.as_str()))
    {
        return None;
    }
    let unquoted = t.trim_start_matches(['\'', '"']);
    if !starts_path(unquoted) {
        return None;
    }
    let line = &t[..t.find('\n').unwrap_or(t.len())];
    let resolve = |raw: &str| -> Option<String> {
        let raw = raw.trim_end();
        let raw = match (raw.chars().next(), raw.chars().last()) {
            (Some(q @ ('\'' | '"')), Some(e)) if q == e && raw.len() > 1 => &raw[1..raw.len() - 1],
            _ => raw,
        };
        let mut path = String::new();
        let mut chars = raw.chars();
        while let Some(c) = chars.next() {
            // drag and drop escapes spaces and shell characters: `My\ File.md` — but a
            // backslash is a separator on Windows, never an escape there
            #[cfg(not(windows))]
            path.push(if c == '\\' {
                chars.next().unwrap_or('\\')
            } else {
                c
            });
            #[cfg(windows)]
            path.push(c);
        }
        if let Some(rest) = path.strip_prefix("~/") {
            path = format!("{}/{rest}", home_dir()?);
        }
        let p = Path::new(&path);
        (path.len() > 1 && p.exists()).then_some(path)
    };
    let mut cuts: Vec<usize> = line
        .char_indices()
        .filter(|(i, c)| c.is_whitespace() && !line[..*i].ends_with('\\'))
        .map(|(i, _)| i)
        .collect();
    cuts.push(line.len());
    for &cut in cuts.iter().rev() {
        if let Some(path) = resolve(&line[..cut]) {
            let is_dir = Path::new(&path).is_dir();
            return Some((path, is_dir, t[cut..].trim().to_string()));
        }
    }
    None
}

/// Whether `s` begins an absolute path as people write them: `/…` and `~/…` everywhere, and
/// `C:\…`, `C:/…`, `\\server\…` too (recognized on every platform, so a path pasted from
/// another machine still works).
pub(super) fn starts_path(s: &str) -> bool {
    if s.starts_with('/') || s.starts_with("~/") || s.starts_with("\\") {
        return true;
    }
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

/// The user's home directory: `HOME`, or `USERPROFILE` where that is not set (Windows).
pub(super) fn home_dir() -> Option<String> {
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var("USERPROFILE").ok())
}

/// A path as the user writes it: the home prefix becomes `~` (it is also what the footer
/// and the picker chips show, so the same directory always reads the same way).
pub(super) fn tilde_home(path: &str) -> String {
    match home_dir().and_then(|h| path.strip_prefix(&h).map(|r| (h, r.to_string()))) {
        Some((_, rest)) if !rest.is_empty() => format!("~{rest}"),
        _ => path.to_string(),
    }
}

/// The prompt for a submission that leads with a path: name it as a file (or directory),
/// and when nothing else was written, ask for what a bare path almost always means.
pub(super) fn file_prompt(text: &str) -> Option<String> {
    let (path, is_dir, rest) = leading_path(text)?;
    let label = if is_dir {
        t("目录", "Directory")
    } else {
        t("文件", "File")
    };
    Some(if rest.is_empty() {
        if is_dir {
            tr!("{label}：{path}\n请查看这个目录，了解里面有什么。"
                | "{label}: {path}\nPlease look through this directory to see what is in it.")
        } else {
            tr!("{label}：{path}\n请阅读这个文件，理解它的内容。"
                | "{label}: {path}\nPlease read this file and understand what it says.")
        }
    } else {
        format!("{label}：{path}\n{rest}")
    })
}

/// Command extras for a prompt/supplement: text plus optional image paths to upload.
pub(super) fn prompt_extras(text: String, images: Vec<String>) -> Vec<(&'static str, Value)> {
    let mut extras = vec![("text", Value::String(text))];
    if !images.is_empty() {
        extras.push(("images", json!(images)));
    }
    extras
}

/// Rough cell width: CJK/fullwidth codepoints take 2 cells. Good enough for scroll math and the cursor.
/// Display width in terminal columns. Delegates to unicode-width — the same
/// crate ratatui uses to lay out text — so click/selection mapping can never
/// drift from what's actually on screen (emoji counted 1 by the old hand-rolled
/// table rendered as 2 columns, shifting every mapping right of the cursor).
pub fn display_width(s: &str) -> usize {
    use unicode_width::UnicodeWidthStr;
    s.width()
}

/// A ⚙ line's call is cut to fit the chat width at draw time; this is the width
/// used before the first draw (and for the stored line text).
pub(super) const BRIEF_CHARS: usize = 160;

/// The call part of a ⚙ line, fitted into `avail` columns: the first line, cut
/// with `…` when it is too wide, plus `（共 N 行）` when the call has more lines.
pub(super) fn fit_call(call: &str, avail: usize) -> String {
    let n = call.lines().count();
    let more = if n > 1 {
        tr!("（共 {n} 行）" | " ({n} lines)")
    } else {
        String::new()
    };
    tango_core::tool_brief::fit_call(call, avail, &more)
}

/// Collapsed thinking shows this many lines / chars before the expand hint.
pub(super) const THINK_PREVIEW_LINES: usize = 3;
pub(super) const THINK_PREVIEW_CHARS: usize = 240;

/// The thinking icon: one robot emoji (2 cells; unicode-width agrees with the
/// renderer). The live block's motion comes from the ▍ bar's color wave.
pub(super) const THINK_ICON: &str = "🤖";
/// draft text column inside the input block: the mode-colored bar, then one gap
pub(super) const INPUT_X: u16 = 2;
/// Width the ?choices dialog grows to on a wide terminal (it wraps the question, the option
/// labels and its hint inside it, so nothing is cut)
/// every dialog's width: 90% of the terminal, with a margin of at least 4 columns on a
/// side — a wide screen has the room, and a dialog that leaves most of it empty reads
/// as a cramped box in the middle
pub(super) const CHOICE_DIALOG_W: u16 = 100;
pub(super) fn dialog_width(term_w: u16) -> u16 {
    let margin = (term_w / 12).clamp(2, 12);
    (term_w.saturating_sub(margin * 2))
        .max(CHOICE_DIALOG_W.min(term_w))
        .min(term_w)
}
/// ASCII mode's thinking icon.
pub(super) const THINK_ICON_ASCII: &str = "*";

/// ASCII mode: emoji become plain ASCII stand-ins (known ones by meaning, any
/// other wide emoji as `*`); variation selectors and ZWJ vanish.
pub(super) fn asciify(s: &str) -> String {
    use unicode_width::UnicodeWidthChar;
    s.chars()
        .filter(|c| !matches!(c, '\u{FE0F}' | '\u{200D}'))
        .map(|c| match c {
            '❓' | '❔' => '?',
            '➕' => '+',
            '📂' | '📁' => '>',
            '📋' | '≡' => '#',
            '🖼' | '▣' => '@',
            '✅' | '✔' => 'v',
            '❌' => 'x',
            '⚠' => '!',
            c if (c as u32 >= 0x1F000 || (0x2600..0x27C0).contains(&(c as u32)))
                && c.width() == Some(2) =>
            {
                '*'
            }
            c => c,
        })
        .collect()
}

/// What a thinking line shows: short blocks in full; long ones as a preview with the
/// hint glued after its …, or in full plus a collapse hint when expanded. `teach`: the
/// first collapsed block of the run names the gesture; later ones only say how much
/// is hidden — the double-click is learned once, repeating it on every block is noise.
pub(super) fn thinking_view(text: &str, expanded: bool, teach: bool) -> String {
    let chars = text.chars().count();
    let lines = text.lines().count();
    if lines <= THINK_PREVIEW_LINES && chars <= THINK_PREVIEW_CHARS {
        return text.to_string();
    }
    if expanded {
        return tr!("{text}\n双击收起思考" | "{text}\nDouble-click to collapse the thinking");
    }
    let mut preview = String::new();
    for (i, line) in text.lines().take(THINK_PREVIEW_LINES).enumerate() {
        if i > 0 {
            preview.push('\n');
        }
        preview.push_str(line);
    }
    let preview: String = preview.chars().take(THINK_PREVIEW_CHARS).collect();
    let hidden = chars.saturating_sub(preview.chars().count());
    if teach {
        tr!(
            "{preview} … 双击展开思考（还有 {hidden} 字 · 共 {lines} 行）"
                | "{preview} … Double-click to expand the thinking ({hidden} more characters · {lines} lines)"
        )
    } else {
        tr!("{preview} …（还有 {hidden} 字 · 共 {lines} 行）"
            | "{preview} … ({hidden} more characters · {lines} lines)")
    }
}

/// Draws a dialog box, also keeping its hint keys as click targets (topmost dialog last).
pub(super) fn dialog_frame(
    buttons: &mut Vec<HintButton>,
    f: &mut Frame,
    area: Rect,
    title: &str,
    hint: &str,
    theme: Theme,
) -> Rect {
    let (inner, mut found) = render_dialog_buttons(f, area, title, hint, theme);
    buttons.append(&mut found);
    inner
}

/// A session id as people type it: a uuid's last '-' part (12 hex digits, which
/// `/resume`, `--resume` and `/send` accept); any other id stays whole.
/// The raw session rows of a `sessions` result, by id: what the picker reads its marks and
/// operations from (pinned, archived, live, tags, idleDays, path …).
pub(super) fn session_rows_from(d: &Value) -> std::collections::HashMap<String, Value> {
    let mut map = std::collections::HashMap::new();
    for s in d["sessions"].as_array().into_iter().flatten() {
        if let Some(id) = s["id"].as_str() {
            map.insert(id.to_string(), s.clone());
        }
    }
    map
}

/// The picker rows for a `sessions` result: two lines each (title and meta), with the
/// manager's marks (live/pinned/archived/goal) as a prefix on the title and idle days, a
/// known cost and tags on the meta line.
pub(super) fn session_pick_items(d: &Value) -> Vec<PickItem> {
    d["sessions"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    let id = s["id"].as_str()?.to_string();
                    // the first user prompt is the identity;
                    // uuid prefixes never told anyone anything
                    let topic = s["topic"].as_str().unwrap_or("");
                    let date = {
                        // relative time when serve sends it ("3 小时前"),
                        // the raw stamp as fallback
                        let ago = s["ago"].as_str().unwrap_or("");
                        if ago.is_empty() {
                            s["createdAt"]
                                .as_str()
                                .unwrap_or("")
                                .replace('T', " ")
                        } else {
                            ago.to_string()
                        }
                    };
                    // the raw first prompt is a poor identity: scheduled
                    // tasks and role prompts read as half sentences, and
                    // repeats are indistinguishable. Show a short id plus
                    // what kind of session it is on the meta line instead.
                    // the same short id the target window shows in its status bar
                    let id8: String = short_session(&id).to_string();
                    let (scheduled, cleaned) = match topic.strip_prefix("[scheduled task \"") {
                        Some(rest) => match rest.split_once("\"]") {
                            Some((task, tail)) => (Some(task.to_string()), tail.trim_start().to_string()),
                            None => (None, topic.to_string()),
                        },
                        None => (None, topic.to_string()),
                    };
                    let kind = match &scheduled {
                        Some(task) => tr!("定时 {task}" | "task {task}"),
                        None => t("会话", "chat").to_string(),
                    };
                    let alias = s["alias"].as_str().unwrap_or("").trim();
                    let name = s["name"].as_str().unwrap_or("");
                    let label = if !name.is_empty() {
                        name.to_string()
                    } else if cleaned.is_empty() {
                        id8.clone()
                    } else {
                        let mut c: String = cleaned.chars().take(48).collect();
                        if cleaned.chars().count() > 48 {
                            c.push('…');
                        }
                        c
                    };
                    let label = if alias.is_empty() {
                        label
                    } else {
                        format!("{alias} · {label}")
                    };
                    let mut badges = String::new();
                    if s["live"] == json!(true) {
                        badges.push_str("● ");
                    }
                    if s["pinned"] == json!(true) {
                        badges.push_str("★ ");
                    }
                    if s["archived"] == json!(true) {
                        badges.push_str("▣ ");
                    }
                    if s["hasGoal"] == json!(true) {
                        badges.push_str("◎ ");
                    }
                    let label = format!("{badges}{label}");
                    let cwd = s["cwd"].as_str().unwrap_or("");
                    let cwd_base = cwd.rsplit('/').next().unwrap_or(cwd);
                    let mut note = tr!(
                        "{id8} · {kind} · {cwd_base} · {} 条 · {date}" | "{id8} · {kind} · {cwd_base} · {} msgs · {date}",
                        s["messages"].as_u64().unwrap_or(0)
                    );
                    if let Some(days) = s["idleDays"].as_f64().filter(|d| *d >= 1.0) {
                        note.push_str(&format!(" · {} {:.0}d", t("闲置", "idle"), days));
                    }
                    if s["costKnown"] == json!(true)
                        && let Some(c) = s["costUsd"].as_f64().filter(|c| *c >= 0.005)
                    {
                        note.push_str(&format!(" · ${c:.2}"));
                    }
                    if let Some(tags) = s["tags"].as_array().filter(|a| !a.is_empty()) {
                        let tags: Vec<&str> = tags.iter().filter_map(|t| t.as_str()).collect();
                        note.push_str(&format!(" · #{}", tags.join(" #")));
                    }
                    Some(PickItem {
                        group: String::new(),
                        note,
                        warn: false,
                        current: s["current"].as_bool().unwrap_or(false),
                        label,
                        id,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The detail pane's text for a `session_detail` row.
pub(super) fn session_detail_text(s: &Value) -> String {
    let mut out = String::new();
    let mut line = |k: &str, v: &str| {
        if !v.is_empty() {
            out.push_str(&format!("{k}: {v}\n"));
        }
    };
    line(&t("会话", "Session"), s["id"].as_str().unwrap_or(""));
    line(&t("名称", "Name"), s["name"].as_str().unwrap_or(""));
    if let Some(a) = s["alias"].as_str().filter(|a| !a.is_empty()) {
        line("Alias", a);
    }
    line(&t("目录", "Directory"), s["cwd"].as_str().unwrap_or(""));
    line(t("分支", "Branch"), s["branch"].as_str().unwrap_or(""));
    line(&t("模型", "Model"), s["model"].as_str().unwrap_or(""));
    line(&t("创建", "Created"), s["createdAt"].as_str().unwrap_or(""));
    if let Some(last) = s["lastActivityAt"].as_str() {
        let idle = s["idleDays"]
            .as_f64()
            .map(|d| format!(" ({} {d:.1}d)", t("闲置", "idle")))
            .unwrap_or_default();
        line(&t("最近活动", "Last activity"), &format!("{last}{idle}"));
    }
    line(
        &t("消息", "Messages"),
        &s["messages"].as_u64().unwrap_or(0).to_string(),
    );
    let tok = &s["tokens"];
    line(
        &t("Token", "Tokens"),
        &format!(
            "in {} · out {} · cacheRead {} · cacheWrite {}",
            tok["input"].as_u64().unwrap_or(0),
            tok["output"].as_u64().unwrap_or(0),
            tok["cacheRead"].as_u64().unwrap_or(0),
            tok["cacheWrite"].as_u64().unwrap_or(0)
        ),
    );
    if s["costKnown"] == json!(true) {
        line(
            &t("花费 (USD)", "Cost (USD)"),
            &format!("${:.4}", s["costUsd"].as_f64().unwrap_or(0.0)),
        );
    }
    let mut marks: Vec<String> = Vec::new();
    if s["live"] == json!(true) {
        marks.push(t("● 运行中", "● live").to_string());
    }
    if s["pinned"] == json!(true) {
        marks.push(t("★ 置顶", "★ pinned").to_string());
    }
    if s["archived"] == json!(true) {
        marks.push(t("▣ 已归档", "▣ archived").to_string());
    }
    if s["hasGoal"] == json!(true) {
        marks.push(t("◎ 有 goal", "◎ has goal").to_string());
    }
    if !marks.is_empty() {
        line(&t("标记", "Marks"), &marks.join(" · "));
    }
    if let Some(tags) = s["tags"].as_array().filter(|a| !a.is_empty()) {
        let tags: Vec<&str> = tags.iter().filter_map(|t| t.as_str()).collect();
        line(&t("标签", "Tags"), &tags.join(", "));
    }
    if let Some(g) = s["goalText"].as_str().filter(|g| !g.is_empty()) {
        line("Goal", g);
    }
    line(
        &t("快照", "Snapshots"),
        &s["snapshots"].as_u64().unwrap_or(0).to_string(),
    );
    if let Some(p) = s["lockPid"].as_u64() {
        line(&t("锁 pid", "Lock pid"), &p.to_string());
    }
    if let Some(f) = s["forkOf"].as_str() {
        line(&t("fork 自", "Forked from"), short_session(f));
    }
    if let Some(u) = s["usageByModel"].as_object().filter(|m| !m.is_empty()) {
        out.push_str(&format!("\n{}:\n", t("按模型", "By model")));
        for (m, v) in u {
            out.push_str(&format!(
                "  {m}: in {} · out {} · cacheRead {}\n",
                v["input"].as_u64().unwrap_or(0),
                v["output"].as_u64().unwrap_or(0),
                v["cacheRead"].as_u64().unwrap_or(0)
            ));
        }
    }
    if let Some(p) = s["path"].as_str() {
        out.push_str(&format!("\n{p}\n"));
    }
    out
}

pub(super) fn short_session(id: &str) -> &str {
    match id.rsplit_once('-') {
        Some((_, tail))
            if id.len() == 36
                && tail.len() == 12
                && tail.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            tail
        }
        _ => id,
    }
}

/// Cut `s` to at most `width` columns, ending in … when anything was dropped.
pub(super) fn clip_to_width(s: &str, width: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    if display_width(s) <= width {
        return format!("{s}{}", " ".repeat(width - display_width(s)));
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if w + cw + 1 > width {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.push('…');
    out
}

/// the permission modal's command preview: rows shown before it scrolls
pub(super) const PERM_PREVIEW_ROWS: usize = 8;

/// how long a first Ctrl+C on an empty input waits for the second one
pub(super) const EXIT_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);
/// shown on the input rule while the second Ctrl+C would exit
pub(super) fn exit_hint() -> &'static str {
    t("再按一次 Ctrl+C 退出", "Press Ctrl+C again to exit")
}
