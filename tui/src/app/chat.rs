use super::*;

#[derive(Clone, Debug)]
pub(super) struct ChatRow {
    pub(super) line: usize,
    pub(super) cs: usize, // char start (into the source line text)
    pub(super) ce: usize, // char end, exclusive
    pub(super) text: String,
    /// display column this row starts at: 0 for full-width rows, the bubble's
    /// block indent for user rows
    pub(super) x: u16,
    /// user rows render as a right-positioned bg bubble (interior left-aligned)
    pub(super) user: bool,
    /// thinking rows carry a left "▍ " gutter whose color scrolls while busy
    pub(super) think: bool,
    /// rounded top/bottom frame row of a user bubble — styled, never selectable
    pub(super) border: bool,
    /// one row of the wordmark: drawn from the gradient, never wrapped or selected
    pub(super) wordmark: bool,
    /// a row of an inline sub-agent log panel, with the tone it draws in: decoration of
    /// its task line (carries that line's index), never a click target or folded row
    pub(super) panel: Option<Tone>,
    /// the panel frame's top-right cell is a button: it grows the window (or folds it
    /// back down when the window is already at its cap). Set on that one cell only.
    pub(super) panel_button: bool,
}

/// Right-position the rows of user lines into one bg bubble per line: all rows of
/// a line share a block indent computed from the widest row (+ interior padding),
/// so wrapped lines align inside a rectangle hugging the right margin.
/// Blank columns kept between a user bubble's right │ and the terminal edge.
pub(super) const BUBBLE_MARGIN: usize = 1;

/// The thinking bar's color wave: dim → bright cyan → dim, one slot per row.
/// A phase of (frame − row) makes the bright band flow down the block.
pub(super) static THINK_EPOCH: std::sync::LazyLock<std::time::Instant> =
    std::sync::LazyLock::new(std::time::Instant::now);
pub(super) const THINK_WAVE: [Color; 8] = [
    Color::Rgb(18, 48, 60),
    Color::Rgb(24, 84, 104),
    Color::Rgb(32, 130, 160),
    Color::Rgb(60, 190, 220),
    Color::Rgb(120, 225, 240),
    Color::Rgb(60, 190, 220),
    Color::Rgb(32, 130, 160),
    Color::Rgb(24, 84, 104),
];
/// The same wave in xterm 256-color cube stand-ins (the rule sweep's palette).
pub(super) const THINK_WAVE_256: [Color; 8] = [
    Color::Indexed(23),
    Color::Indexed(24),
    Color::Indexed(31),
    Color::Indexed(38),
    Color::Indexed(123),
    Color::Indexed(38),
    Color::Indexed(31),
    Color::Indexed(24),
];
pub(super) const THINK_FRAME_MS: u128 = 120;

/// The work dot's shapes, one breath: an outline, a dot inside, a fuller one, filled, and back
/// through the same shapes. Shape only — the rule line picks the colour, so a stalled turn
/// breathes grey and the band's tone shows through either way. A dot whose colour changed would
/// be saying something else (a warning, a state); this one only says "still here".
pub(super) const DOT_BREATH: [char; 6] = ['○', '⊙', '◉', '●', '◉', '⊙'];
/// The same breath in ASCII mode, where the circle glyphs may not be in the font.
pub(super) const DOT_ASCII: [char; 6] = ['.', ':', '*', 'O', '*', ':'];
/// Think frames per shape — two of the 120 ms frames, so a breath is about 1.4 s; a shape a
/// good bit slower than the band, because the dot is read out of the corner of the eye.
pub(super) const DOT_SHAPE_FRAMES: u128 = 2;

/// The thinking wave this terminal can show: 24-bit, or the 256-color cube.
pub(super) fn think_wave() -> &'static [Color; 8] {
    if supports_truecolor() {
        &THINK_WAVE
    } else {
        &THINK_WAVE_256
    }
}

/// Color of the thinking bar cell at global row `g` on animation frame `frame`
/// (~120ms apart). `animate` false (idle, or animations off) → flat dim gray.
pub(super) fn thinking_bar_color(frame: u128, local_row: usize, animate: bool) -> Color {
    if !animate {
        return Color::DarkGray;
    }
    let wave = think_wave();
    let phase = (frame + wave.len() as u128).wrapping_sub(local_row as u128) % wave.len() as u128;
    wave[phase as usize]
}

/// What the rule's band says about the turn, in order of visual priority: the model's
/// output first, the work of a tool under it, then waiting, and silence last.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Band {
    /// Output arrived in the last 0.5 s (the model's text or thinking, a tool's result, a
    /// sub-agent's step): the bright cyan band runs.
    Streaming,
    /// Nothing arrived for a moment, but a foreground tool is still running (a command, an MCP
    /// call, a sub-agent): a subdued violet band drifts. It keeps drifting as long as the tool
    /// runs — the work is real, only not the model's.
    Tool,
    /// Nothing arrived for a moment and no tool runs — the model between tokens, before its
    /// first one, a permission wait under 10 s: the cyan band drifts, slow.
    Waiting,
    /// No output for 10 s and no tool running (a permission wait, a stream gone quiet): the
    /// band stops and the rule dims.
    Stalled,
}

impl Band {
    /// Cells per animation frame: the model's output runs, everything else drifts, silence stops.
    pub(super) fn speed(self) -> u64 {
        match self {
            Band::Streaming => 2,
            Band::Tool | Band::Waiting => 1,
            Band::Stalled => 0,
        }
    }
}

/// `since_output`: how long ago anything reached tango. `tool_running`: a foreground tool call
/// is in flight (and no permission dialog is holding it — then nothing runs yet). When both
/// the model and a tool are at work the model wins: its output is what the band shows.
pub(super) fn band_state(since_output: std::time::Duration, tool_running: bool) -> Band {
    match since_output.as_millis() {
        0..500 => Band::Streaming,
        500..10_000 if tool_running => Band::Tool,
        500..10_000 => Band::Waiting,
        _ if tool_running => Band::Tool,
        _ => Band::Stalled,
    }
}

/// Color of rule cell `x` when the sweep head is at `head` (wrapping over
/// `width` cells): a 7-cell band with a bright core over the dim rule — cyan
/// for the model's output and for waiting, a subdued violet while a tool does
/// the work. None = the cell keeps the plain rule style.
pub(super) fn sweep_color(x: usize, head: u64, width: usize, band: Band) -> Option<Color> {
    if width == 0 || band == Band::Stalled {
        return None;
    }
    let head = (head % width as u64) as usize;
    // the band moves right: cells to the head's left are its fading trail
    let behind = (head + width - x % width) % width;
    const BAND: [Color; 7] = [
        Color::Rgb(120, 225, 240),
        Color::Rgb(90, 205, 230),
        Color::Rgb(60, 180, 215),
        Color::Rgb(45, 150, 185),
        Color::Rgb(35, 120, 150),
        Color::Rgb(28, 92, 116),
        Color::Rgb(22, 70, 88),
    ];
    // xterm 256-color cube stand-ins, bright cyan down to dark teal
    const BAND_256: [u8; 7] = [123, 87, 45, 38, 31, 24, 23];
    // a tool at work: the same shape in violet, a step dimmer than the cyan — it never
    // outshines the model's output
    const TOOL: [Color; 7] = [
        Color::Rgb(150, 132, 205),
        Color::Rgb(118, 102, 172),
        Color::Rgb(92, 78, 140),
        Color::Rgb(70, 58, 108),
        Color::Rgb(54, 44, 84),
        Color::Rgb(42, 34, 66),
        Color::Rgb(32, 26, 50),
    ];
    const TOOL_256: [u8; 7] = [141, 135, 98, 97, 60, 54, 17];
    let violet = band == Band::Tool;
    if supports_truecolor() {
        if violet {
            TOOL.get(behind).copied()
        } else {
            BAND.get(behind).copied()
        }
    } else if violet {
        TOOL_256.get(behind).map(|&i| Color::Indexed(i))
    } else {
        BAND_256.get(behind).map(|&i| Color::Indexed(i))
    }
}

/// The running gear's color cycle: same cyan family as the thinking wave, one
/// step every 2 frames (~240ms). Without truecolor the same four steps come
/// from the xterm 256-color cube.
pub(super) fn gear_color(frame: u128, animate: bool) -> Color {
    if !animate {
        return Color::DarkGray;
    }
    const GEAR_WAVE: [Color; 4] = [
        Color::Rgb(120, 225, 240),
        Color::Rgb(60, 190, 220),
        Color::Rgb(32, 130, 160),
        Color::Rgb(24, 84, 104),
    ];
    // the same steps in the 256-color cube (the thinking wave's stand-ins)
    const GEAR_WAVE_256: [Color; 4] = [
        Color::Indexed(123),
        Color::Indexed(38),
        Color::Indexed(31),
        Color::Indexed(24),
    ];
    let wave = if supports_truecolor() {
        &GEAR_WAVE
    } else {
        &GEAR_WAVE_256
    };
    wave[(frame / 2 % 4) as usize]
}

/// 24-bit color support: COLORTERM=truecolor/24bit or a *-direct TERM. Cached:
/// the environment does not change while we run.
pub(super) fn supports_truecolor() -> bool {
    static CACHED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| {
        let colorterm = std::env::var("COLORTERM")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let term = std::env::var("TERM").unwrap_or_default();
        colorterm.contains("truecolor") || colorterm.contains("24bit") || term.ends_with("direct")
    })
}

pub(super) fn layout_user_bubbles(rows: &mut Vec<ChatRow>, is_user: &[bool], width: usize, bubble: bool) {
    let mut i = 0;
    while i < rows.len() {
        let line = rows[i].line;
        let user = is_user.get(line).copied().unwrap_or(false);
        let end = rows[i..]
            .iter()
            .position(|r| r.line != line)
            .map(|n| i + n)
            .unwrap_or(rows.len());
        if user && rows[i..end].iter().any(|r| !r.text.is_empty()) {
            for r in &mut rows[i..end] {
                r.user = true;
            }
            if bubble {
                let maxw = rows[i..end]
                    .iter()
                    .map(|r| display_width(&r.text))
                    .max()
                    .unwrap_or(0);
                // rounded frame: │+space each side, hugging the right edge. The renderer's
                // interior is width - x - 4, so x leaves exactly maxw columns of text plus
                // the frame's own 4 — otherwise a full row's │ lands one column off the ╮.
                let x = width.saturating_sub(maxw + 5 + BUBBLE_MARGIN) as u16;
                for r in &mut rows[i..end] {
                    r.x = x;
                }
                // wrap the text rows in top/bottom border rows of the same block
                let top = ChatRow {
                    think: false,
                    line: rows[i].line,
                    cs: rows[i].cs,
                    ce: rows[i].cs,
                    text: String::new(),
                    x,
                    user: true,
                    border: true,
                    wordmark: false,
                    panel: None,
                    panel_button: false,
                };
                let bottom = ChatRow {
                    think: false,
                    cs: rows[end - 1].ce,
                    ce: rows[end - 1].ce,
                    ..top.clone()
                };
                rows.insert(end, bottom);
                rows.insert(i, top);
                // the framed group now occupies [i, end+2): both inserts shifted it
                // past `end`, so skipping only `end` would re-frame the tail
                i = end + 2;
                continue;
            }
        }
        i = end;
    }
}

/// The char index a screen column lands on within a row, walking display widths
/// from the row's own start (bubble rows carry an indent + one interior pad).
/// Columns left of the row clamp to 0; past the end, to the char count.
pub(super) fn row_char_at(row: &ChatRow, column: u16) -> usize {
    let start = row.x as usize
        + 2 * usize::from(row.user)   // │ + interior pad
        + 2 * usize::from(row.think); // ▍ + gutter pad
    let mut col = (column as usize).saturating_sub(start);
    let mut idx = 0usize;
    for ch in row.text.chars() {
        let w = display_width(&ch.to_string());
        if col < w {
            break;
        }
        col -= w;
        idx += 1;
    }
    idx
}

/// Wrap with per-line widths: user lines bound for a bordered bubble wrap
/// narrower (2 border/pad columns each side); everything else uses the full width.
/// A run of markdown table rows is laid out with ratatui's `Table` instead, so each
/// cell wraps inside its column rather than the whole row wrapping at the screen edge.
pub(super) fn wrap_chat_rows_mixed(
    texts: &[String],
    width: usize,
    is_user: &[bool],
    think: &[bool],
    wordmark: &[bool],
    bubble: bool,
) -> Vec<ChatRow> {
    let mut rows = Vec::new();
    let w = width.max(1);
    let mut line = 0;
    while line < texts.len() {
        if let Some(n) = markdown_table_run(&texts[line..]) {
            for (src, text) in render_markdown_table(&texts[line..line + n], w) {
                rows.push(ChatRow {
                    line: line + src,
                    cs: 0,
                    ce: text.chars().count(),
                    text,
                    x: 0,
                    user: is_user.get(line + src).copied().unwrap_or(false),
                    think: false,
                    border: false,
                    wordmark: false,
                    panel: None,
                    panel_button: false,
                });
            }
            line += n;
            continue;
        }
        let text = &texts[line];
        let user = is_user.get(line).copied().unwrap_or(false);
        // thinking lines wrap 2 columns narrower via the flagged wrapper (the "▍ "
        // gutter); bubble-bound user lines reserve the frame columns
        let lw = if user && bubble {
            w.saturating_sub(4 + BUBBLE_MARGIN).max(1)
        } else {
            w
        };
        let is_think = think.get(line).copied().unwrap_or(false);
        let is_wordmark = wordmark.get(line).copied().unwrap_or(false);
        let mut part = wrap_chat_rows_flagged(std::slice::from_ref(text), lw, &[is_think]);
        for r in &mut part {
            // wrap_chat_rows indexes within the single-line slice — restore the
            // real source-line index so grouping/mapping stay correct
            r.line = line;
            r.user = user;
            r.wordmark = is_wordmark;
        }
        rows.extend(part);
        line += 1;
    }
    rows
}

/// `[HH:MM] ` that chat_lines() prepends when timestamps are on, or nothing.
pub(super) fn timestamp_prefix(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    if b.len() >= 8
        && b[0] == b'['
        && b[3] == b':'
        && b[6] == b']'
        && b[7] == b' '
        && b[1].is_ascii_digit()
        && b[2].is_ascii_digit()
        && b[4].is_ascii_digit()
        && b[5].is_ascii_digit()
    {
        Some(&s[..8])
    } else {
        None
    }
}

pub(super) fn without_timestamp(s: &str) -> &str {
    timestamp_prefix(s).map_or(s, |p| &s[p.len()..])
}

/// A stored markdown row: `| cells |`, not a fenced line (those are indented).
pub(super) fn is_pipe_row(s: &str) -> bool {
    without_timestamp(s).starts_with('|')
}

pub(super) fn is_separator_cells(core: &str) -> bool {
    core.contains('-') && core.chars().all(|c| matches!(c, '-' | ':' | '|' | ' '))
}

pub(super) fn clean_cell(cell: &str) -> String {
    cell.trim()
        .replace("**", "")
        .replace('`', "")
        .trim()
        .to_string()
}

/// How many leading lines form one markdown table (at least two real rows).
pub(super) fn markdown_table_run(texts: &[String]) -> Option<usize> {
    let mut n = 0;
    while n < texts.len() && is_pipe_row(&texts[n]) {
        n += 1;
    }
    if n == 0 {
        return None;
    }
    let rows = parse_pipe_rows(&texts[..n]);
    (rows.len() >= 2).then_some(n)
}

/// (source index within the run, cells) for every non-separator row.
pub(super) fn parse_pipe_rows(texts: &[String]) -> Vec<(usize, Vec<String>)> {
    let mut rows = Vec::new();
    for (i, line) in texts.iter().enumerate() {
        if !is_pipe_row(line) {
            break;
        }
        let core = without_timestamp(line).trim().trim_matches('|');
        if core.is_empty() || is_separator_cells(core) {
            continue;
        }
        rows.push((i, core.split('|').map(clean_cell).collect()));
    }
    rows
}

/// Wrap `text` to `width` columns with ratatui's paragraph wrapper.
pub(super) fn wrap_cell(text: &str, width: u16) -> Vec<String> {
    if text.is_empty() || width == 0 {
        return vec![String::new()];
    }
    let height = (text.chars().count() as u16).saturating_add(1).max(1);
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    Widget::render(
        Paragraph::new(text).wrap(Wrap { trim: false }),
        area,
        &mut buf,
    );
    let mut lines = buffer_lines(&buf);
    while lines.len() > 1 && lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

pub(super) fn buffer_lines(buf: &Buffer) -> Vec<String> {
    let mut out = Vec::with_capacity(buf.area.height as usize);
    for y in 0..buf.area.height {
        let mut s = String::new();
        let mut skip = 0u16;
        for x in 0..buf.area.width {
            let sym = buf[(x, y)].symbol();
            let cw = display_width(sym) as u16;
            if skip == 0 {
                s.push_str(sym);
            }
            skip = skip.max(cw).saturating_sub(1);
        }
        out.push(s.trim_end().to_string());
    }
    out
}

/// Column widths that fit `total`, shrinking the widest columns first. The
/// returned widths are what ratatui's horizontal layout actually assigns, which
/// is what `Table` will paint.
pub(super) fn table_column_widths(naturals: &[usize], total: u16, spacing: u16) -> Vec<u16> {
    let n = naturals.len();
    if n == 0 || total == 0 {
        return Vec::new();
    }
    let gaps = spacing.saturating_mul(n.saturating_sub(1) as u16);
    let avail = total.saturating_sub(gaps).max(n as u16) as u32;
    let mut widths: Vec<u16> = naturals.iter().map(|&w| (w as u16).max(1)).collect();
    let mut sum: u32 = widths.iter().map(|&w| w as u32).sum();
    while sum > avail {
        let i = widths
            .iter()
            .enumerate()
            .max_by_key(|(_, w)| *w)
            .map(|(i, _)| i)
            .unwrap_or(0);
        if widths[i] <= 1 {
            break;
        }
        widths[i] -= 1;
        sum -= 1;
    }
    let rects = Layout::horizontal(widths.iter().copied().map(Constraint::Length))
        .spacing(spacing)
        .split(Rect::new(0, 0, total, 1));
    rects.iter().take(n).map(|r| r.width.max(1)).collect()
}

/// Lay a markdown table out with ratatui's `Table`. Each returned row is
/// `(source index within the run, visible text)` and fits in `width` columns.
/// The header is followed by a `─` rule; cells wrap inside their column.
pub(super) fn render_markdown_table(texts: &[String], width: usize) -> Vec<(usize, String)> {
    let rows = parse_pipe_rows(texts);
    if rows.len() < 2 || width == 0 {
        return Vec::new();
    }
    let gutter = timestamp_prefix(&texts[0]).map(|p| (p.to_string(), display_width(p)));
    let inner = width
        .saturating_sub(gutter.as_ref().map(|(_, g)| *g).unwrap_or(0))
        .max(1);
    let cols = rows.iter().map(|(_, c)| c.len()).max().unwrap_or(0);
    if cols == 0 {
        return Vec::new();
    }
    const SPACING: u16 = 2;
    let naturals: Vec<usize> = (0..cols)
        .map(|c| {
            rows.iter()
                .filter_map(|(_, cells)| cells.get(c))
                .map(|cell| display_width(cell))
                .max()
                .unwrap_or(1)
                .max(1)
        })
        .collect();
    let widths = table_column_widths(&naturals, inner as u16, SPACING);
    if widths.len() != cols {
        return Vec::new();
    }
    let wrapped: Vec<Vec<Vec<String>>> = rows
        .iter()
        .map(|(_, cells)| {
            (0..cols)
                .map(|c| wrap_cell(cells.get(c).map(String::as_str).unwrap_or(""), widths[c]))
                .collect()
        })
        .collect();
    let constraints: Vec<Constraint> = widths.iter().copied().map(Constraint::Length).collect();
    let header_h = wrapped[0].iter().map(|c| c.len()).max().unwrap_or(1).max(1) as u16;
    let header = Row::new(
        wrapped[0]
            .iter()
            .map(|lines| lines.join("\n"))
            .collect::<Vec<_>>(),
    )
    .height(header_h);
    let mut body_h = 0u16;
    let body: Vec<Row> = wrapped
        .iter()
        .skip(1)
        .map(|cells| {
            let h = cells.iter().map(|c| c.len()).max().unwrap_or(1).max(1) as u16;
            body_h = body_h.saturating_add(h);
            Row::new(
                cells
                    .iter()
                    .map(|lines| lines.join("\n"))
                    .collect::<Vec<_>>(),
            )
            .height(h)
        })
        .collect();
    let total_h = header_h.saturating_add(body_h).max(1);
    let area = Rect::new(0, 0, inner as u16, total_h);
    let mut buf = Buffer::empty(area);
    let table = Table::new(body, constraints)
        .header(header)
        .column_spacing(SPACING);
    Widget::render(table, area, &mut buf);
    let painted = buffer_lines(&buf);
    let mut out = Vec::new();
    let header_src = rows[0].0;
    for line in painted.iter().take(header_h as usize) {
        out.push((header_src, line.clone()));
    }
    let rule_w = widths.iter().map(|&w| w as usize).sum::<usize>()
        + SPACING as usize * cols.saturating_sub(1);
    out.push((header_src, "─".repeat(rule_w.min(inner))));
    let mut y = header_h as usize;
    for (cells, (src, _)) in wrapped.iter().skip(1).zip(rows.iter().skip(1)) {
        let h = cells.iter().map(|c| c.len()).max().unwrap_or(1);
        for line in painted.iter().skip(y).take(h) {
            out.push((*src, line.clone()));
        }
        y += h;
    }
    if let Some((prefix, g)) = gutter {
        for (i, (_, line)) in out.iter_mut().enumerate() {
            if i == 0 {
                line.insert_str(0, &prefix);
            } else {
                line.insert_str(0, &" ".repeat(g));
            }
        }
    }
    out
}

/// Word wrap with char-index tracking; long words (URLs, CJK runs) hard-split at width.
pub(super) fn wrap_chat_rows(texts: &[String], width: usize) -> Vec<ChatRow> {
    wrap_chat_rows_flagged(texts, width, &[])
}

/// Wrap with per-line flags: a thinking line reserves its 2-column "▍ " gutter,
/// so it wraps 2 columns narrower to keep the text inside the chat area.
pub(super) fn wrap_chat_rows_flagged(texts: &[String], width: usize, think: &[bool]) -> Vec<ChatRow> {
    let mut rows = Vec::new();
    for (line, text) in texts.iter().enumerate() {
        let think = think.get(line).copied().unwrap_or(false);
        let w = width
            .max(1)
            .saturating_sub(if think { 2 } else { 0 })
            .max(1);
        let chars: Vec<char> = text.chars().collect();
        if chars.is_empty() {
            rows.push(ChatRow {
                line,
                cs: 0,
                ce: 0,
                text: String::new(),
                x: 0,
                user: false,
                think,
                border: false,
                wordmark: false,
                panel: None,
                panel_button: false,
            });
            continue;
        }
        // a newline is a hard row break: wrap each segment on its own, with char
        // offsets still indexing the whole line (the '\n' itself belongs to no row)
        let mut seg_start = 0usize;
        while seg_start <= chars.len() {
            let seg_end = chars[seg_start..]
                .iter()
                .position(|&c| c == '\n')
                .map(|n| seg_start + n)
                .unwrap_or(chars.len());
            wrap_segment(&mut rows, line, &chars, seg_start, seg_end, w, think);
            seg_start = seg_end + 1;
        }
    }
    rows
}

// Match display_width's string semantics without allocating a String per character.
fn char_width(ch: char) -> usize {
    display_width(ch.encode_utf8(&mut [0; 4]))
}

/// Wrap chars[start..end] (no newlines inside) into rows of at most `w` columns.
pub(super) fn wrap_segment(
    rows: &mut Vec<ChatRow>,
    line: usize,
    chars: &[char],
    start: usize,
    end: usize,
    w: usize,
    think: bool,
) {
    if start == end {
        rows.push(ChatRow {
            line,
            cs: start,
            ce: start,
            text: String::new(),
            x: 0,
            user: false,
            think,
            border: false,
            wordmark: false,
            panel: None,
            panel_button: false,
        });
        return;
    }
    let chars = &chars[..end];
    {
        // split into tokens: runs of spaces stay attached to the preceding word end
        let mut cs = start;
        let mut idx = start;
        while idx < chars.len() {
            // find the next break candidate: end of a word + space run
            let mut end = idx;
            let mut width_so_far = 0usize;
            let mut last_space: Option<usize> = None;
            while end < chars.len() {
                let cw = char_width(chars[end]);
                if end > idx && width_so_far + cw > w {
                    break;
                }
                width_so_far += cw;
                if chars[end] == ' ' {
                    last_space = Some(end);
                }
                end += 1;
            }
            // The run after the last space, and whether it is a long stretch of CJK: such a
            // run has no spaces to break at, but breaks between any two of its characters.
            let next_word = last_space.map(|s| {
                let word = &chars[s + 1..];
                let until = word.iter().position(|&c| c == ' ').unwrap_or(word.len());
                let (cols, wide) = word[..until]
                    .iter()
                    .fold((0usize, false), |(cols, wide), c| {
                        let width = char_width(*c);
                        (cols + width, wide || width == 2)
                    });
                (cols, wide)
            });
            let long_cjk = next_word.is_some_and(|(word_w, wide)| word_w > w / 2 && wide);
            let (row_end, next) = if end >= chars.len() {
                (end, end)
            } else if long_cjk {
                // fill this row: the Chinese sentence is not pushed whole to the next one
                let cut = cjk_cut(&chars[..end], idx, end);
                (cut, cut)
            } else if let Some(sp) = last_space.filter(|s| {
                // a word that can't fit a whole row anyway (URL) is hard-split right here
                // instead — otherwise a lone "❯ " is left on its own row
                *s > idx && next_word.is_some_and(|(ww, _)| ww <= w)
            }) {
                // break after the last space inside the window (word wrap)
                (sp + 1, sp + 1)
            } else {
                (end, end) // hard split: single long word
            };
            let piece: String = chars[cs..row_end].iter().collect();
            rows.push(ChatRow {
                line,
                cs,
                ce: row_end,
                text: piece,
                x: 0,
                user: false,
                think,
                border: false,
                wordmark: false,
                panel: None,
                panel_button: false,
            });
            cs = next;
            idx = next;
            // leading spaces of the next row are kept for continuity (word wrap breaks
            // after the last space inside the window); an old "skip leading spaces" loop
            // here had a break-only body — dead code, removed
        }
    }
}

/// Where a row of CJK text that overflows at `end` is cut: at the edge, unless that would
/// slice through a Latin word or an id sitting inside the Chinese (`config.json`) — then
/// just before it. A wide character at the edge is already a clean break.
pub(super) fn cjk_cut(chars: &[char], idx: usize, end: usize) -> usize {
    let wide = |c: char| char_width(c) == 2;
    let mut cut = end;
    while cut > idx + 1 && !wide(chars[cut - 1]) && chars[cut - 1] != ' ' {
        cut -= 1;
    }
    if cut <= idx + 1 { end } else { cut }
}

pub(super) fn parse_utc_offset(s: &str) -> Option<i64> {
    // "+0800" / "-0530" — length checked BEFORE split_at (empty used to panic)
    if s.len() < 5 {
        return None;
    }
    let (sign, rest) = s.split_at(1);
    let hours: i64 = rest.get(0..2)?.parse().ok()?;
    let mins: i64 = rest.get(2..4)?.parse().ok()?;
    let mag = hours * 3600 + mins * 60;
    Some(if sign == "-" { -mag } else { mag })
}
