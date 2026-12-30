use super::*;

/// Local UTC offset in seconds, from libc's mktime/localtime (no hardcoded timezone).
pub(super) fn local_utc_offset_seconds() -> i64 {
    #[cfg(unix)]
    {
        // std does not expose tm_gmtoff; use the TIMERSUB-free trick: compare mktime on
        // a UTC-normalized struct. Cheap fallback: read TZ offset via `date +%z` once.
        use std::sync::OnceLock;
        static OFFSET: OnceLock<i64> = OnceLock::new();
        *OFFSET.get_or_init(|| {
            let out = std::process::Command::new("date")
                .arg("+%z")
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .and_then(|s| parse_utc_offset(s.trim()))
                .unwrap_or(0);
            out
        })
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// Query the current macOS input source via macism (no args = print current).
/// None when macism is missing — the whole feature then stays off.
pub(super) fn ime_current() -> Option<String> {
    let out = std::process::Command::new("macism").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if id.is_empty() { None } else { Some(id) }
}

pub(super) fn ime_switch(id: &str) -> bool {
    std::process::Command::new("macism")
        .arg(id)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Only keyboard layouts named ABC (any variant) count as "no switch needed".
pub(super) fn ime_should_switch(current: &str) -> bool {
    !(current == "com.apple.keylayout.ABC" || current == "com.apple.keylayout.US")
}

/// Rewrite markdown links for display: `[text](target)` becomes the bare label,
/// `![alt](target)` becomes an `[image: alt]` chip (the attachment-chip convention,
/// ASCII-safe). Returns the displayed text plus one LinkRef per rewrite, in order.
/// The label is what draw/click re-find in the displayed text, so no char ranges
/// need to survive view rewrites. Empty link text falls back to the target itself.
pub(super) fn take_links(text: &str) -> (String, Vec<LinkRef>) {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut links = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let image = chars[i] == '!' && i + 1 < chars.len() && chars[i + 1] == '[';
        let open = if image { i + 1 } else { i };
        if chars[open] == '[' {
            if let Some(close) = chars[open + 1..].iter().position(|&c| c == ']') {
                let close = open + 1 + close;
                if close + 1 < chars.len() && chars[close + 1] == '(' {
                    if let Some(paren) = chars[close + 2..].iter().position(|&c| c == ')') {
                        let paren = close + 2 + paren;
                        let inner: String = chars[open + 1..close].iter().collect();
                        let target: String =
                            chars[close + 2..paren].iter().collect::<String>().trim().to_string();
                        if !target.is_empty() {
                            let label = if image {
                                let alt = inner.trim();
                                if alt.is_empty() {
                                    tr!("[图片]" | "[image]").to_string()
                                } else {
                                    tr!("[图片: {alt}]" | "[image: {alt}]").to_string()
                                }
                            } else if inner.trim().is_empty() {
                                target.clone()
                            } else {
                                inner
                            };
                            out.push_str(&label);
                            links.push(LinkRef {
                                label,
                                target,
                            });
                            i = paren + 1;
                            continue;
                        }
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    (out, links)
}

/// Where each LinkRef's label sits in `text`, as char ranges, searched in order
/// (each search starts after the previous match). `None` for a label the view
/// rewrite dropped (e.g. asciify); the ref index travels with the range so a
/// missing label never misaligns the rest.
pub(super) fn link_label_ranges(text: &str, links: &[LinkRef]) -> Vec<(usize, usize, usize)> {
    if links.is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut ranges = Vec::new();
    let mut from = 0usize;
    for (ri, link) in links.iter().enumerate() {
        let label: Vec<char> = link.label.chars().collect();
        if label.is_empty() || from + label.len() > chars.len() {
            continue;
        }
        if let Some(pos) = (from..=chars.len() - label.len())
            .find(|&s| chars[s..s + label.len()] == label[..])
        {
            ranges.push((pos, pos + label.len(), ri));
            from = pos + label.len();
        }
    }
    ranges
}

/// One wrapped row's displayed chars as spans: the parts covered by markdown-link
/// `ranges` (char indices into the source line) draw in `link_style`, the rest in
/// `base`. `src` is the source line's chars and `row_cs` where this row starts in it;
/// ranges reaching outside the row are clipped to its chars (a label may wrap).
pub(super) fn link_row_spans(
    chars: &[char],
    src: &[char],
    row_cs: usize,
    ranges: &[(usize, usize, usize)],
    base: Style,
    link_style: Style,
) -> Vec<Span<'static>> {
    if ranges.is_empty() {
        return vec![Span::styled(chars.iter().collect::<String>(), base)];
    }
    let local = |idx: usize| {
        src[row_cs..idx.min(src.len())]
            .iter()
            .filter(|&&c| c != '\n')
            .count()
    };
    let mut spans: Vec<Span> = Vec::new();
    let mut pos = 0usize;
    for &(ls, le, _) in ranges {
        if le <= row_cs || ls >= row_cs + src.len() {
            continue;
        }
        let a = local(ls.max(row_cs)).min(chars.len());
        let b = local(le).min(chars.len());
        if a >= b || a < pos {
            continue;
        }
        if a > pos {
            spans.push(Span::styled(chars[pos..a].iter().collect::<String>(), base));
        }
        spans.push(Span::styled(chars[a..b].iter().collect::<String>(), link_style));
        pos = b;
    }
    if pos < chars.len() {
        spans.push(Span::styled(chars[pos..].iter().collect::<String>(), base));
    }
    spans
}

/// Scan a rendered chat line for the first token that looks like and IS an existing
/// local file or directory (absolute, ./…, ../… or ~/…). Clicking a file opens
/// the read-only viewer; a directory opens the system file manager.
/// Position-aware: the click must land on the path's own characters — a path
/// elsewhere in the line is not a click target.
pub(super) fn find_existing_file_path(text: &str, click_idx: usize) -> Option<String> {
    let bytes: Vec<char> = text.chars().collect();
    let starts: Vec<&[char]> = vec![
        &['/'],
        &['.', '/'],
        &['.', '.', '/'],
        &['~', '/'],
        &['\\', '\\'],
    ];
    // a drive letter: `C:\…` or `C:/…`
    let drive = |cs: &[char]| {
        cs.len() >= 3
            && cs[0].is_ascii_alphabetic()
            && cs[1] == ':'
            && (cs[2] == '\\' || cs[2] == '/')
    };
    let mut best: Option<String> = None;
    let mut i = 0;
    while i < bytes.len() {
        let matched = starts.iter().any(|s| bytes[i..].starts_with(s)) || drive(&bytes[i..]);
        if !matched {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < bytes.len() && (bytes[j].is_alphanumeric() || "._-/@+=~\\:".contains(bytes[j])) {
            j += 1;
        }
        if click_idx >= i && click_idx < j {
            let raw: String = bytes[i..j].iter().collect();
            let cleaned = raw
                .trim_end_matches(|c: char| ".,;:!?\"')]".contains(c))
                .to_string();
            let no_line = cleaned.trim_end_matches(|c: char| c.is_ascii_digit() || c == ':');
            let expanded = if let Some(rest) = no_line.strip_prefix('~') {
                format!("{}{rest}", home_dir().unwrap_or_default())
            } else {
                no_line.to_string()
            };
            if expanded.len() > 1
                && (std::path::Path::new(&expanded).is_file()
                    || std::path::Path::new(&expanded).is_dir())
            {
                best = Some(expanded);
            }
        }
        i = j.max(i + 1);
    }
    best
}

/// One rendered terminal row of the chat: which source line, which char range, what text.
/// Owning the wrap (instead of ratatui's Paragraph) is what makes character-exact
/// mouse selection possible.
/// Which list owns the input box's rule when a manager is open.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Manager {
    Todo,
    Queue,
    Problems,
    Background,
}
