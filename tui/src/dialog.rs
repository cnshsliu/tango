//! Application modal standard: rounded complete borders, themed surface/title,
//! a key-hint row inside the frame above the bottom border (a blank row between it and
//! the content), and content confined to the returned inner rectangle.
//! App routes input by focus: viewer → permission → picker → completion → chat;
//! modal scrolling and clicks must never leak into the transcript below.

use crate::theme::Theme;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub struct DialogPalette {
    pub surface: Color,
    pub title_bg: Color,
    border: Color,
    title_fg: Color,
    hint: Color,
    /// behind a modal dialog: the rest of the screen, dimmed, so the surface stands out
    /// whatever the terminal's own background is
    pub scrim: Color,
    /// what text under the scrim keeps: readable as a shape, clearly behind the dialog
    pub scrim_text: Color,
}

impl DialogPalette {
    pub fn for_theme(theme: Theme) -> Self {
        if theme.light {
            Self {
                surface: Color::Rgb(251, 251, 249),
                title_bg: Color::Rgb(218, 228, 238),
                border: Color::Rgb(115, 120, 128),
                title_fg: Color::Rgb(24, 35, 48),
                hint: Color::Rgb(80, 85, 90),
                scrim: Color::Rgb(223, 225, 228),
                scrim_text: Color::Rgb(168, 172, 178),
            }
        } else {
            Self {
                surface: Color::Rgb(35, 39, 47),
                title_bg: Color::Rgb(50, 64, 82),
                border: Color::Rgb(94, 102, 116),
                title_fg: Color::Rgb(215, 225, 240),
                hint: Color::Rgb(150, 158, 171),
                scrim: Color::Rgb(11, 12, 16),
                scrim_text: Color::Rgb(58, 64, 76),
            }
        }
    }
}

/// Rows a dialog's hint takes inside the frame when it fits one row: a blank separator
/// row, then the hint. A hint that wraps needs `hint_block_rows` instead.
pub const HINT_ROWS: u16 = 2;

/// A clickable key in a dialog's bottom hint: where it is drawn and the key it presses.
pub type HintButton = (Rect, KeyEvent);

/// Draws a dialog box, also returning the hint's keys as buttons. The hint is
/// `key label · key label …`; a key token may list alternatives (`tab/enter`, `n/N`,
/// `↑↓`), each its own button. Tokens that aren't a key (`输入`, `滚轮`, `点击`)
/// stay plain text. A single-key segment's label is part of its button.
pub fn render_dialog_buttons(
    f: &mut Frame,
    area: Rect,
    title: &str,
    hint: &str,
    theme: Theme,
) -> (Rect, Vec<HintButton>) {
    let palette = DialogPalette::for_theme(theme);
    let surface = Style::new().bg(palette.surface);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(palette.border).bg(palette.surface))
        .style(surface)
        .title(Span::styled(
            format!(" {title} "),
            Style::new()
                .fg(palette.title_fg)
                .bg(palette.title_bg)
                .add_modifier(Modifier::BOLD),
        ));
    let mut inner = block.inner(area);
    f.render_widget(Clear, area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return (inner, Vec::new());
    }
    // the hint is the last rows inside the frame, a blank row above them; the bottom border
    // stays a plain line. A hint wider than the frame takes rows: it breaks between its
    // ` · ` segments, at a newline, and inside a segment too long for one row — nothing is
    // cut off. Too short for all that, the hint keeps its first rows.
    let rows = hint_rows(hint, inner.width) as u16;
    let reserved = (1 + rows).min(inner.height);
    let block = Rect::new(inner.x, inner.y + inner.height - reserved, inner.width, reserved);
    inner.height -= reserved;
    let plain = Style::new().fg(palette.hint).bg(palette.surface);
    let key_style = Style::new().fg(palette.title_fg).bg(palette.title_bg);
    let blank = u16::from(block.height > rows);
    let hint_area = Rect::new(block.x, block.y + blank, block.width, block.height - blank);
    let buttons = draw_hint(f, hint, hint_area, plain, key_style);
    (inner, buttons)
}

/// A run of a hint's row: the text, the key it stands for when it is a key token (and so
/// is drawn as one), and the columns its button also covers after the key — its label.
struct Piece {
    text: String,
    key: Option<KeyEvent>,
    extra: u16,
}

/// Rows a hint needs at `width` columns — one row per line of `hint_lines`.
pub fn hint_rows(hint: &str, width: u16) -> usize {
    hint_lines(hint, width).len()
}

/// The hint laid out as rows at `width` columns. Each row starts with a space; a segment
/// that does not fit breaks to the next row, and one wider than a whole row is word-wrapped
/// (a word wider than the row hard-split), so long text — a remembered path, say — reads
/// whole instead of being cut at the border.
fn hint_lines(hint: &str, width: u16) -> Vec<Vec<Piece>> {
    // one column of margin on the right: a row that fills the frame reads as if cut
    let w = width.max(2) as usize - 1;
    let space = || Piece { text: " ".into(), key: None, extra: 0 };
    let mut rows: Vec<Vec<Piece>> = vec![vec![space()]];
    let mut x = 1usize;
    for (hard, seg) in segments(hint) {
        let mut sep = if hard { 0 } else { 3 };
        let seg_w = UnicodeWidthStr::width(seg);
        // not on this row: a newline, or no room after the ` · ` separator
        if (hard || x + sep + seg_w > w) && x > 1 {
            rows.push(vec![space()]);
            x = 1;
            sep = 0;
        }
        if x == 1 {
            sep = 0;
        }
        if sep > 0 {
            rows.last_mut().unwrap().push(Piece { text: " · ".into(), key: None, extra: 0 });
            x += sep;
        }
        let (head, rest) = match seg.split_once(' ') {
            Some((h, r)) => (h, Some(r)),
            None => (seg, None),
        };
        let alts = alternatives(head);
        let keys: Vec<Option<KeyEvent>> = alts.iter().map(|(_, a)| parse_key(a)).collect();
        // key and label when the segment has one; else the whole text plain (it may wrap)
        let pieces: Vec<(String, Option<KeyEvent>, u16)> = if keys.iter().all(Option::is_none) {
            vec![(seg.to_string(), None, 0)]
        } else {
            let mut out = Vec::new();
            for ((alt_sep, alt), key) in alts.iter().zip(&keys) {
                if !alt_sep.is_empty() {
                    out.push((alt_sep.to_string(), None, 0));
                }
                // a single key's button also covers its label (clipped to the row below)
                let label = match rest {
                    Some(r) if alts.len() == 1 => 1 + UnicodeWidthStr::width(r) as u16,
                    _ => 0,
                };
                out.push((alt.to_string(), *key, label));
            }
            if let Some(r) = rest {
                out.push((format!(" {r}"), None, 0));
            }
            out
        };
        // place the pieces; the segment fits this row whole unless it was wider than a
        // row, and then a run that does not fit continues on the next row
        for (text, key, extra) in pieces {
            let mut first = true;
            let mut left = text.as_str();
            while !left.is_empty() {
                // a key token starts a row rather than ending one; its label just fills
                // whatever the row still holds
                if x >= w || (first && key.is_some() && x > 1 && UnicodeWidthStr::width(left) > w - x) {
                    rows.push(vec![space()]);
                    x = 1;
                }
                let take = fit_width(left, w - x).max(left.chars().next().map_or(0, char::len_utf8));
                let (head, tail) = left.split_at(take);
                rows.last_mut().unwrap().push(Piece {
                    text: head.to_string(),
                    key: if first { key } else { None },
                    extra: if first { extra } else { 0 },
                });
                x += UnicodeWidthStr::width(head);
                left = tail;
                first = false;
                // the chunk ended at a break: the rest starts the next row
                if !left.is_empty() {
                    rows.push(vec![space()]);
                    x = 1;
                }
            }
        }
    }
    rows
}

/// Bytes of `s` that fit in `width` columns, breaking at the last space or path separator
/// that fits (it stays on this row) — a word wider than the whole row is cut at the column.
fn fit_width(s: &str, width: usize) -> usize {
    let (mut w, mut cut, mut brk) = (0usize, 0usize, None);
    for (i, c) in s.char_indices() {
        let cw = UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw > width {
            break;
        }
        w += cw;
        cut = i + c.len_utf8();
        // a path reads better broken after its separators than mid-name
        if c == ' ' || c == '/' {
            brk = Some(cut);
        }
    }
    if cut == s.len() {
        return cut;
    }
    // that break only when it leaves something on both rows
    match brk {
        Some(at) if at > 1 && at < s.len() => at,
        _ => cut,
    }
}

/// Rows a dialog's hint takes inside the frame at that inner width: a blank row, then the
/// hint's rows (`HINT_ROWS` is this for a hint that fits one row).
pub fn hint_block_rows(hint: &str, inner_width: u16) -> u16 {
    1 + hint_rows(hint, inner_width) as u16
}

/// Columns a hint takes on one row when nothing forces it to wrap: its text, the space
/// `draw_hint` leaves before it, and the one it keeps after.
pub fn hint_one_row_width(hint: &str) -> usize {
    let w: usize = hint_lines(hint, u16::MAX)
        .first()
        .map(|row| row.iter().map(|p| UnicodeWidthStr::width(p.text.as_str())).sum())
        .unwrap_or(0);
    w.max(2)
}

/// Columns the first row of a hint takes when it has at most `max_w` to wrap in.
pub fn hint_first_row_width(hint: &str, max_w: u16) -> usize {
    hint_lines(hint, max_w)
        .first()
        .map(|row| row.iter().map(|p| UnicodeWidthStr::width(p.text.as_str())).sum())
        .unwrap_or(0)
}

/// A hint drawn on a row that is not a dialog's: the input box's rule, where the choices
/// panel's keys sit at the right. Only as many rows as `area` has are drawn (the rule has
/// one), the keys stay buttons, and nothing is painted over the cells between them.
pub fn draw_hint_row(f: &mut Frame, hint: &str, area: Rect, theme: Theme) -> Vec<HintButton> {
    if area.width < 4 || area.height == 0 {
        return Vec::new();
    }
    let palette = DialogPalette::for_theme(theme);
    let plain = Style::new().fg(palette.hint);
    let key_style = Style::new().fg(palette.title_fg).bg(palette.title_bg);
    draw_hint(f, hint, area, plain, key_style)
}

/// Draws a dialog box with no hint row — the title, rounded borders, the themed surface —
/// and returns the whole inner rectangle for content (the Queued panel above the input).
pub fn render_dialog_plain(f: &mut Frame, area: Rect, title: &str, theme: Theme) -> Rect {
    let palette = DialogPalette::for_theme(theme);
    let surface = Style::new().bg(palette.surface);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(palette.border).bg(palette.surface))
        .style(surface)
        .title(Span::styled(
            format!(" {title} "),
            Style::new()
                .fg(palette.title_fg)
                .bg(palette.title_bg)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);
    f.render_widget(Clear, area);
    f.render_widget(block, area);
    inner
}

/// One hint key token → the key it stands for; None when it isn't a key (`输入`, `滚轮`).
pub fn parse_key(token: &str) -> Option<KeyEvent> {
    let (mods, name) = match token.split_once('+') {
        Some(("ctrl", rest)) => (KeyModifiers::CONTROL, rest),
        Some(("alt", rest)) => (KeyModifiers::ALT, rest),
        Some(("shift", "tab")) => return Some(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
        _ => (KeyModifiers::NONE, token),
    };
    let code = match name {
        "esc" => KeyCode::Esc,
        "enter" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "空格" | "space" => KeyCode::Char(' '),
        "↑" => KeyCode::Up,
        "↓" => KeyCode::Down,
        "←" => KeyCode::Left,
        "→" => KeyCode::Right,
        "pgup" => KeyCode::PageUp,
        "pgdn" => KeyCode::PageDown,
        _ => {
            let mut chars = name.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_graphic() => KeyCode::Char(c),
                _ => return None,
            }
        }
    };
    Some(KeyEvent::new(code, mods))
}

/// Split one key token into its alternatives, each with the text drawn before it:
/// `tab/enter` → [tab, "/"enter], `↑↓/滚轮` → [↑, ↓, "/"滚轮], `{/}` → [{, "/"}].
/// A lone `/` is itself a key.
fn alternatives(token: &str) -> Vec<(&'static str, &str)> {
    if token == "/" {
        return vec![("", "/")];
    }
    let mut out = Vec::new();
    for (i, part) in token.split('/').enumerate() {
        let sep = if i > 0 { "/" } else { "" };
        let arrows = part.chars().count() > 1 && part.chars().all(|c| "↑↓←→".contains(c));
        if arrows {
            for (k, (at, c)) in part.char_indices().enumerate() {
                out.push((if k == 0 { sep } else { "" }, &part[at..at + c.len_utf8()]));
            }
        } else {
            out.push((sep, part));
        }
    }
    out
}

/// Split a hint into its segments on ` · ` (except inside （…）/(…) — "a 始终允许（记住
/// git · npm）" stays one) and at a newline, which forces the next segment onto a row of its
/// own. The bool is that forced break.
fn segments(hint: &str) -> Vec<(bool, &str)> {
    let mut out = Vec::new();
    let (mut depth, mut start, mut hard) = (0i32, 0, false);
    for (i, c) in hint.char_indices() {
        match c {
            '（' | '(' => depth += 1,
            '）' | ')' => depth -= 1,
            '\n' => {
                out.push((hard, &hint[start..i]));
                start = i + 1;
                hard = true;
            }
            '·' if depth == 0 && hint[..i].ends_with(' ') && hint[i + 2..].starts_with(' ') => {
                out.push((hard, &hint[start..i - 1]));
                start = i + '·'.len_utf8() + 1;
                hard = false;
            }
            _ => {}
        }
    }
    out.push((hard, &hint[start..]));
    out
}

/// Draw the hint's rows over `area` (rows the area does not have are not drawn), returning
/// each key's button: where it was drawn and what it presses.
fn draw_hint(f: &mut Frame, hint: &str, area: Rect, plain: Style, key_style: Style) -> Vec<HintButton> {
    let mut buttons = Vec::new();
    for (i, pieces) in hint_lines(hint, area.width).into_iter().take(area.height as usize).enumerate() {
        let y = area.y + i as u16;
        let mut spans = Vec::new();
        let mut x = area.x;
        for p in pieces {
            let w = UnicodeWidthStr::width(p.text.as_str()) as u16;
            if let Some(k) = p.key {
                let room = (area.x + area.width).saturating_sub(x);
                let width = (w + p.extra).min(room);
                if width > 0 {
                    buttons.push((Rect::new(x, y, width, 1), k));
                }
            }
            spans.push(Span::styled(p.text, if p.key.is_some() { key_style } else { plain }));
            x = x.saturating_add(w);
        }
        f.render_widget(Paragraph::new(Line::from(spans)), Rect::new(area.x, y, area.width, 1));
    }
    buttons
}

/// A modal dialog's backdrop: everything outside `keep` goes to the scrim color, its text to
/// the faint one (styles dropped, so a reversed cell cannot light up). The dialog itself is
/// untouched — it was drawn last, and sits on top.
pub fn dim_outside(f: &mut Frame, keep: Rect, theme: Theme) {
    let palette = DialogPalette::for_theme(theme);
    let buf = f.buffer_mut();
    let width = buf.area.width;
    if width == 0 {
        return;
    }
    for (i, cell) in buf.content.iter_mut().enumerate() {
        let at = Position::new((i as u16) % width, (i as u16) / width);
        if keep.contains(at) {
            continue;
        }
        cell.set_fg(palette.scrim_text).set_bg(palette.scrim);
        cell.modifier = Modifier::empty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use ratatui::{Terminal, backend::TestBackend, layout::Rect};

    #[test]
    fn dialog_draws_complete_rounded_border_and_surface() {
        let mut terminal = Terminal::new(TestBackend::new(20, 8)).unwrap();
        let area = Rect::new(2, 1, 12, 6);
        let mut inner = Rect::default();
        let mut buttons = Vec::new();
        terminal
            .draw(|f| {
                (inner, buttons) = render_dialog_buttons(f, area, "title", "esc 关闭", Theme::dark());
            })
            .unwrap();
        // content: rows 2..4; row 4 blank; row 5 the hint; row 6 the bottom border
        assert_eq!(inner, Rect::new(3, 2, 10, 2));
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(2, 1)].symbol(), "╭");
        assert_eq!(buffer[(13, 1)].symbol(), "╮");
        assert_eq!(buffer[(13, 2)].symbol(), "│");
        assert_eq!(buffer[(13, 6)].symbol(), "╯");
        let row = |y: u16| (3..13).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        assert_eq!(row(4).trim(), "", "a blank row above the hint");
        assert!(row(5).contains("esc"), "the hint is the last inner row: {:?}", row(5));
        assert_eq!(row(6), "─".repeat(10), "the bottom border stays a plain line");
        assert_eq!(buttons[0].0.y, 5);
        assert_eq!(buffer[(2, 5)].symbol(), "│", "the hint sits inside the side borders");
        assert_eq!(
            buffer[(4, 2)].bg,
            DialogPalette::for_theme(Theme::dark()).surface
        );
    }

    fn rows_text(rows: &[Vec<Piece>]) -> Vec<String> {
        rows.iter().map(|r| r.iter().map(|p| p.text.as_str()).collect::<String>()).collect()
    }

    fn draw(hint: &str, area: Rect) -> Vec<HintButton> {
        let mut terminal = Terminal::new(TestBackend::new(area.right(), area.bottom())).unwrap();
        let mut buttons = Vec::new();
        let s = Style::new();
        terminal.draw(|f| buttons = draw_hint(f, hint, area, s, s)).unwrap();
        buttons
    }

    #[test]
    fn hint_keys_become_buttons() {
        let hint = "↑↓/滚轮 滚动 · y 允许 · tab/enter 选择 · 输入 过滤 · ctrl+e 用 nvim 打开 · esc 关闭";
        let lines = hint_lines(hint, 120);
        assert_eq!(lines.len(), 1, "fits one row at 120 columns");
        let text = rows_text(&lines).remove(0);
        assert_eq!(text, format!(" {hint}"), "one row, one leading space");
        let keys: Vec<KeyEvent> = lines[0].iter().filter_map(|p| p.key).collect();
        let k = |c| KeyEvent::new(c, KeyModifiers::NONE);
        assert_eq!(
            keys,
            vec![
                k(KeyCode::Up),
                k(KeyCode::Down),
                k(KeyCode::Char('y')),
                k(KeyCode::Tab),
                k(KeyCode::Enter),
                KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
                k(KeyCode::Esc),
            ],
            "输入 / 滚轮 are not keys"
        );
        // "y 允许" is one button covering key and label, at its drawn column
        let buttons = draw(hint, Rect::new(10, 5, 120, 1));
        let col = |needle: &str| 10 + UnicodeWidthStr::width(&text[..text.find(needle).unwrap()]) as u16;
        assert_eq!((buttons[2].0.x, buttons[2].0.width), (col("y 允许"), 6), "允许 is two wide chars");
        assert_eq!(buttons[5].0.x, col("ctrl+e 用 nvim 打开"));
        assert!(buttons.iter().all(|(r, _)| r.y == 5));
    }

    #[test]
    fn a_wide_hint_breaks_between_segments_instead_of_being_cut() {
        let hint = "↑↓/click select · enter confirm (or number + enter) · last line: your own · esc hide";
        assert_eq!(hint_rows(hint, 98), 1, "the choices dialog's hint fits a wide frame");
        assert_eq!(hint_rows(hint, 70), 2, "on a narrow frame it takes two rows");
        assert_eq!(hint_block_rows(hint, 70), 3, "plus the blank row above it");
        let lines = hint_lines(hint, 70);
        let rows = rows_text(&lines);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].contains("enter confirm") && !rows[0].contains("esc hide"), "{:?}", rows[0]);
        assert!(rows[1].contains("esc hide"), "the tail is on the second row: {:?}", rows[1]);
        // the row the break made carries no separator: it starts with its own option
        assert!(rows[1].trim_start().starts_with("last line"), "{:?}", rows[1]);
        // every row's width fits the area
        for row in &rows {
            let w = UnicodeWidthStr::width(row.as_str());
            assert!(w <= 70, "row {w} columns wide");
        }
        // the keys of the second row are buttons on that row
        let buttons = draw(hint, Rect::new(10, 5, 70, 2));
        let esc = buttons.iter().find(|(_, k)| k.code == KeyCode::Esc).unwrap();
        assert_eq!(esc.0.y, 6);
        // a frame one row short keeps the hint's first row only
        let buttons = draw(hint, Rect::new(10, 5, 70, 1));
        assert!(buttons.iter().all(|(r, _)| r.y == 5));
    }

    #[test]
    fn a_segment_wider_than_a_row_wraps_instead_of_being_cut() {
        let hint = "y allow · a always allow (remember /Users/lucas/.tango/doc-pdf/scripts · rm) · esc close";
        let lines = hint_lines(hint, 40);
        let rows = rows_text(&lines);
        assert!(rows.len() > 2, "a 74-column segment takes three rows at 40: {rows:?}");
        for row in &rows {
            assert!(UnicodeWidthStr::width(row.as_str()) <= 40, "row {row:?}");
        }
        // nothing is lost or drawn twice: the rows read back as the hint
        let squash = |s: &str| s.replace(" · ", "").split_whitespace().collect::<String>();
        assert_eq!(squash(&rows.join(" ")), squash(hint));
        // the key keeps its button on the first row of the wrapped segment
        let a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
        assert!(lines.iter().flatten().any(|p| p.key == Some(a)), "the a key survives the wrap");
    }

    #[test]
    fn a_newline_in_the_hint_puts_that_option_on_its_own_row() {
        let hint = "y allow\nn deny\na always allow\ng always allow, all projects\nc copy the command";
        let lines = hint_lines(hint, 100);
        assert_eq!(lines.len(), 5, "one row per option");
        let rows = rows_text(&lines);
        assert!(rows[0].trim().starts_with("y allow"), "{:?}", rows[0]);
        assert!(rows[1].trim().starts_with("n deny"), "{:?}", rows[1]);
        assert!(rows[4].trim().starts_with("c copy"), "{:?}", rows[4]);
        assert!(rows.iter().all(|r| !r.contains('·')), "no separator on a single-option row");
        let n = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE);
        assert!(lines[1].iter().any(|p| p.key == Some(n)));
    }

    #[test]
    fn a_parenthesized_dot_stays_in_its_segment() {
        assert_eq!(
            segments("y 允许 · a 始终允许（记住 git · npm） · esc 关闭"),
            vec![(false, "y 允许"), (false, "a 始终允许（记住 git · npm）"), (false, "esc 关闭")]
        );
        assert_eq!(segments("y 允许\nn 拒绝"), vec![(false, "y 允许"), (true, "n 拒绝")]);
    }

    #[test]
    fn key_tokens_parse() {
        assert_eq!(parse_key("shift+tab"), Some(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)));
        assert_eq!(parse_key("空格"), Some(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)));
        assert_eq!(parse_key("N"), Some(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::NONE)));
        assert_eq!(parse_key("点击"), None);
        assert_eq!(parse_key("待定"), None);
        let a = alternatives("{/}");
        assert_eq!(a, vec![("", "{"), ("/", "}")]);
        assert_eq!(alternatives("/"), vec![("", "/")]);
    }

    fn luminance(c: Color) -> u32 {
        match c {
            Color::Rgb(r, g, b) => (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000,
            _ => 0,
        }
    }

    #[test]
    fn the_scrim_sets_the_surface_apart_in_both_themes() {
        for (name, theme) in [("dark", Theme::dark()), ("light", Theme::light())] {
            let p = DialogPalette::for_theme(theme);
            assert_ne!(p.scrim, p.surface, "{name}");
            // the scrim is clearly darker than the surface: gray under near-white, near-black under slate
            assert!(luminance(p.scrim) + 20 < luminance(p.surface), "{name}: {:?} vs {:?}", p.scrim, p.surface);
            // the text under it is a little lighter: a shape, clearly behind the dialog
            let step = luminance(p.scrim_text).abs_diff(luminance(p.scrim));
            assert!((15..60).contains(&step), "{name}: {:?} on {:?} = {step}", p.scrim_text, p.scrim);
            // and the surface is not a common terminal background in disguise: it sits well
            // above the darkest dark themes' #16181d / #1a1b26 and below paper white
            let l = luminance(p.surface);
            if theme.light {
                assert!(l >= 248, "{name}: {l}");
            } else {
                assert!(l >= 30, "{name}: {l}");
            }
        }
    }

    #[test]
    fn dim_outside_recolors_everything_but_the_dialog() {
        let mut terminal = Terminal::new(TestBackend::new(20, 8)).unwrap();
        let keep = Rect::new(5, 2, 10, 4);
        let theme = Theme::dark();
        terminal
            .draw(|f| {
                f.render_widget(
                    Paragraph::new("hi").style(Style::new().add_modifier(Modifier::REVERSED)),
                    Rect::new(0, 0, 2, 1),
                );
                dim_outside(f, keep, theme);
            })
            .unwrap();
        let p = DialogPalette::for_theme(theme);
        let b = terminal.backend().buffer();
        // the text stays, faint; a reversed cell cannot light up
        let cell = &b[(0, 0)];
        assert_eq!((cell.symbol(), cell.fg, cell.bg, cell.modifier), ("h", p.scrim_text, p.scrim, Modifier::empty()));
        assert_eq!((b[(19, 7)].fg, b[(19, 7)].bg), (p.scrim_text, p.scrim), "the far corner too");
        assert_eq!(b[(keep.x, keep.y)].bg, Color::Reset, "inside the dialog is not ours to paint");
    }

    #[test]
    fn light_dialog_has_its_own_surface() {
        let dark = DialogPalette::for_theme(Theme::dark());
        let light = DialogPalette::for_theme(Theme::light());
        assert_ne!(dark.surface, light.surface);
        assert_ne!(dark.title_bg, light.title_bg);
    }
}

