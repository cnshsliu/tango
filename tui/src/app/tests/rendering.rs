use super::*;

#[test]
fn typing_during_stream_builds_one_transcript_per_frame() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    for i in 0..120 {
        app.push_user(&format!("question {i}"));
        app.push("这是旧回复，带有 english text and numbers.\n".repeat(6), Tone::Text);
    }
    app.busy = true;
    app.stream = "streaming response 正在输出\n".repeat(100);
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    let mut builds = Vec::new();
    for back in [0, 60] {
        app.scroll_back = back;
        super::super::transcript::TRANSCRIPT_BUILDS.with(|n| n.set(0));
        let start = std::time::Instant::now();
        app.handle(Event::Key(KeyCode::Char('x').into()), &mut serve);
        terminal.draw(|f| app.draw(f)).unwrap();
        let count = super::super::transcript::TRANSCRIPT_BUILDS.with(|n| n.get());
        eprintln!("scroll={back}: key + draw {:?}, {count} transcript builds", start.elapsed());
        builds.push(count);
        assert!(app.prompt_header.is_some());
    }
    assert_eq!(app.input, vec!['x', 'x']);
    assert_eq!(builds, [1, 1]);
}

#[test]
fn narrow_chat_advances_even_when_one_character_is_wider_than_the_row() {
    let rows = wrap_chat_rows(&["中文".into()], 1);
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].cs, rows[1].ce), (0, 2));
}

#[test]
fn image_path_detection_rules() {
    let img = temp_image("detect");
    assert_eq!(image_path_from_paste(&img), Some(img.clone()));
    assert_eq!(
        image_path_from_paste(&format!("  {img} \n")),
        Some(img.clone()),
        "trimmed single line"
    );
    assert_eq!(
        image_path_from_paste(&format!("'{img}'")),
        Some(img.clone()),
        "quoted drag path"
    );
    assert_eq!(
        image_path_from_paste(&format!("{img}\nmore")),
        None,
        "multi-line"
    );
    assert_eq!(
        image_path_from_paste("/no/such/file.png"),
        None,
        "must exist"
    );
    assert_eq!(image_path_from_paste("notes.txt"), None, "not an image ext");
    assert_eq!(image_path_from_paste(""), None);
    let _ = std::fs::remove_file(&img);
}

#[test]
fn pasted_image_becomes_a_clickable_chip_not_a_path() {
    let mut app = App::new();
    let img = temp_image("chip");
    app.insert_paste(&img);
    // displayed as a chip, raw input keeps the real path
    assert_eq!(app.rendered_input().text, "[图片 #1]");
    assert_eq!(app.input.iter().collect::<String>(), img);
    assert_eq!(app.images.len(), 1);
    assert_eq!(app.images[0].path, img);
    assert!(app.lines.iter().any(|l| l.text.contains("已附加图片 #1")));
    // backspace consumes the whole chip atomically
    app.cursor = app.input.len();
    app.backspace_input();
    assert!(app.input.is_empty());
    assert!(app.pastes.is_empty());
    let _ = std::fs::remove_file(&img);
}

#[test]
fn non_image_paste_is_unchanged() {
    let mut app = App::new();
    app.insert_paste("just some text");
    assert_eq!(app.rendered_input().text, "just some text");
    assert!(app.images.is_empty());
}

#[test]
fn image_rides_the_next_prompt_as_upload_and_marker() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let img = temp_image("send");
    app.insert_paste(&img);
    for c in "看看这张图".chars() {
        app.insert_char(c);
    }
    app.send_prompt(&mut serve);
    assert_eq!(serve.sent.len(), 1);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "prompt");
    assert_eq!(sent["images"], json!([img]));
    let text = sent["text"].as_str().unwrap();
    assert!(text.contains("[图片 #1]"), "marker in text: {text}");
    assert!(text.contains("看看这张图"));
    assert!(!text.contains(&img), "the long path is not sent as text");
    // input cleared, but the registry keeps the path so the chat chip stays clickable
    assert!(app.input.is_empty());
    assert_eq!(app.images.len(), 1);
    assert!(app.lines.iter().any(|l| l.text.contains("[图片 #1]")));
    let _ = std::fs::remove_file(&img);
}

#[test]
fn image_only_prompt_is_sendable() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let img = temp_image("only");
    app.insert_paste(&img);
    app.send_prompt(&mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["text"], "[图片 #1]");
    assert_eq!(sent["images"], json!([img]));
    let _ = std::fs::remove_file(&img);
}

#[test]
fn queued_image_prompt_keeps_its_images_until_drained() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    let img = temp_image("queue");
    app.insert_paste(&img);
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    assert_eq!(app.local_queue.len(), 1);
    assert_eq!(app.local_queue[0].images, vec![img.clone()]);
    assert!(serve.sent.is_empty(), "queued, not sent yet");
    // the running turn finishes → the queued image prompt goes out with its images
    app.frame(
        json!({"type": "result", "id": app.prompt_id, "ok": true, "data": {}}),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "prompt");
    assert_eq!(sent["images"], json!([img]));
    let _ = std::fs::remove_file(&img);
}

#[test]
fn draft_stash_restores_the_image_chip() {
    let mut app = App::new();
    let img = temp_image("stash");
    app.insert_paste(&img);
    app.toggle_draft_stash();
    assert!(app.input.is_empty());
    app.toggle_draft_stash();
    assert_eq!(app.rendered_input().text, "[图片 #1]");
    let (text, images) = app.take_submission();
    assert_eq!(text, "[图片 #1]");
    assert_eq!(images, vec![img.clone()]);
    let _ = std::fs::remove_file(&img);
}

#[test]
fn input_rule_carries_work_on_the_left_and_the_tip_on_the_right() {
    use ratatui::{Terminal, backend::TestBackend};
    let plain = Style::new();
    let text = |l: &Line| {
        l.spans
            .iter()
            .map(|s| s.content.to_string())
            .collect::<String>()
    };

    let l = App::rule_line("idle", vec![], 40, plain, plain, None);
    assert_eq!(display_width(&text(&l)), 40);
    assert!(text(&l).starts_with("─ idle ─"), "{}", text(&l));

    let l = App::rule_line(
        "\\o/ 12s · ↓14.0k",
        vec![Span::styled(" ctrl+o 看工具 ─", plain)],
        60,
        plain,
        plain,
        None,
    );
    let t = text(&l);
    assert_eq!(display_width(&t), 60);
    assert!(t.starts_with("─ \\o/ 12s · ↓14.0k ─"), "{t}");
    assert!(t.ends_with(" ctrl+o 看工具 ─"), "{t}");

    // too narrow for both: the tip goes, then the counter, then the timer
    let t = text(&App::rule_line(
        "\\o/ 12s · ↓14.0k",
        vec![Span::styled(" ctrl+o 看工具 ─", plain)],
        24,
        plain,
        plain,
        None,
    ));
    assert!(t.contains("12s") && !t.contains("看工具"), "{t}");
    let t = text(&App::rule_line(
        "\\o/ 12s · ↓14.0k",
        vec![],
        12,
        plain,
        plain,
        None,
    ));
    assert!(t.contains("\\o/") && !t.contains("↓"), "{t}");
    let t = text(&App::rule_line(
        "\\o/ 12s · ↓14.0k",
        vec![],
        8,
        plain,
        plain,
        None,
    ));
    assert_eq!(display_width(&t), 8, "{t}");

    // on screen it is the input box's first row
    let mut app = App::new();
    app.busy = true;
    app.turn_started = Some(std::time::Instant::now() - std::time::Duration::from_secs(45));
    app.turn_chars = 14_000;
    let mut terminal = Terminal::new(TestBackend::new(70, 14)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let b = terminal.backend().buffer();
    let row: String = (0..70).map(|x| b[(x, app.input_area.y)].symbol()).collect();
    assert!(
        row.starts_with("╭ ") && row.contains("45s") && row.contains("↓14.0k"),
        "{row}"
    );
    assert!(
        row.ends_with('╮') && row.contains("/queue"),
        "long-turn tip on the right: {row}"
    );
}

/// The input box wears rounded corners: the rule is its top edge, the block's last row its
/// bottom one. Widths are unchanged (one glyph for one), the corners are frame-coloured —
/// the bottom-left carries the accent, it being the mode bar's cell.
#[test]
fn the_input_box_wears_rounded_corners() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    app.busy = true;
    app.turn_started = Some(std::time::Instant::now());
    let mut t = Terminal::new(TestBackend::new(50, 14)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let b = t.backend().buffer();
    let y = app.input_area.y;
    let row: String = (0..50).map(|x| b[(x, y)].symbol()).collect();
    assert!(row.starts_with('╭'), "top-left: {row}");
    assert!(row.ends_with('╮'), "top-right: {row}");
    let bottom = y + app.input_area.height - 1;
    let brow: String = (0..50).map(|x| b[(x, bottom)].symbol()).collect();
    assert!(
        brow.starts_with('╰') && brow.ends_with('╯'),
        "bottom border: {brow}"
    );
    assert!(
        brow.chars().skip(1).take(48).all(|c| c == '─'),
        "a real bottom line, not an open edge: {brow}"
    );
    // plain frame borders on the terminal's own background — the tint is interior only,
    // and the text keeps a column of air before the right border
    let muted = b[(25, bottom)].fg; // a dash of the bottom border
    assert_eq!(b[(0, y + 1)].symbol(), "│");
    assert_eq!(b[(0, y + 1)].fg, muted);
    assert_ne!(
        b[(0, y + 1)].bg,
        app.theme.input_bg(),
        "no tint on the border"
    );
    assert_eq!(b[(49, y + 1)].symbol(), "│");
    assert_eq!(b[(49, y + 1)].fg, muted);
    assert_eq!(
        b[(25, y + 1)].bg,
        app.theme.input_bg(),
        "the interior stays tinted"
    );
    // idle keeps the corners too (the box is still a box when nothing runs)
    let mut app = App::new();
    let mut t = Terminal::new(TestBackend::new(50, 14)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let b = t.backend().buffer();
    let row: String = (0..50).map(|x| b[(x, app.input_area.y)].symbol()).collect();
    assert!(row.starts_with('╭') && row.ends_with('╮'), "idle: {row}");
}

#[test]
fn multiline_prompt_renders_as_rows_inside_one_frame() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    app.push_user("第一行\n\nthird");
    let mut t = Terminal::new(TestBackend::new(40, 12)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let b = t.backend().buffer();
    let rows: Vec<String> = (0..12)
        .map(|y| (0..40).map(|x| b[(x, y)].symbol().to_string()).collect())
        .collect();
    // wide chars leave a blank continuation cell, so compare with spaces removed
    let at = |needle: &str| {
        rows.iter()
            .position(|r| r.replace(' ', "").contains(needle))
    };
    let first = at("❯第一行").expect("marker and first line share a row");
    assert_eq!(at("third"), Some(first + 2), "{rows:#?}");
    assert!(
        rows[first - 1].contains('╭') && rows[first + 3].contains('╰'),
        "{rows:#?}"
    );
    assert!(
        rows[first + 1].trim_end().ends_with('│'),
        "blank row is framed: {rows:#?}"
    );
    assert!(!rows.iter().any(|r| r.contains('⏎')));
}

#[test]
fn bubble_right_bar_lines_up_with_the_frame_corners() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    // a collapsed paste: the first row fills the bubble exactly, the rest are shorter
    let text = format!(
        "给香港政府一些建议，你要说人话，口语化 {}",
        "补充说明 ".repeat(60)
    );
    app.push_user(&text);
    for w in [120u16, 80, 40, 24] {
        let mut t = Terminal::new(TestBackend::new(w, 24)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let b = t.backend().buffer();
        let mut cols = Vec::new();
        // the chat rows only: the input box under them is a different frame with its own
        // corners, and is allowed to edge the screen
        for y in 0..app.input_area.y {
            if let Some(x) = (0..w).rev().find(|&x| "│╮╯".contains(b[(x, y)].symbol())) {
                cols.push(x);
            }
        }
        assert!(cols.len() >= 3, "a framed bubble at width {w}: {cols:?}");
        assert!(
            cols.iter().all(|c| *c == cols[0]),
            "right edge misaligned at width {w}: {cols:?}"
        );
        assert_eq!(
            cols[0],
            w - 1 - BUBBLE_MARGIN as u16,
            "the bubble keeps a {BUBBLE_MARGIN}-column right margin at width {w}"
        );
    }
}

#[test]
fn narrow_status_bar_keeps_work_cost_and_todo_and_drops_the_rest() {
    let mut app = App::new();
    app.model = "apikeyfan/claude-opus-5-5".into();
    app.mode = "ask".into();
    app.cost = 0.1234;
    app.busy = true;
    app.turn_started = Some(std::time::Instant::now());
    app.session = "1d587483".into();
    app.session_full = "1d587483-0000".into();
    app.context_window = 200_000;
    app.context_tokens = 54_000;
    app.current_prompt = Some("帮我优化数据库查询性能的问题".into());
    app.todos.push(TodoItem {
        kind: TodoKind::Suggest { text: "x".into() },
    });

    let text_at = |app: &mut App, w: u16| -> String {
        let spans = app.status_spans(w);
        let s: String = spans.iter().map(|s| s.content.to_string()).collect();
        assert!(display_width(&s) <= w as usize, "width {w} overflowed: {s}");
        s
    };
    let wide = text_at(&mut app, 200);
    assert!(
        wide.contains("sess") && wide.contains("ctx") && wide.contains("▶"),
        "{wide}"
    );

    for w in [60u16, 40, 30, 20, 12, 6] {
        let s = text_at(&mut app, w);
        if w >= 12 {
            // the amount in CNY always stays — it is the figure the bill is paid in
            assert!(s.contains("¥0.82"), "the cost in CNY stays at {w}: {s}");
        }
        if w >= 20 {
            // the USD accounting figure is the secondary one: it is clipped when the bar
            // is too narrow to hold both
            assert!(s.contains("$0.1234"), "and the USD figure at {w}: {s}");
        }
        assert!(
            !s.contains("↓") && !s.contains("working"),
            "work moved to the input rule: {s}"
        );
        assert!(
            !s.contains("ctx") && !s.contains("sess"),
            "ctx/sess go first at {w}: {s}"
        );
        if w >= 30 {
            assert!(s.contains("❓"), "todo badge stays at {w}: {s}");
        }
    }
    let s = text_at(&mut app, 40);
    assert!(!s.contains("claude-opus-5-5"), "model name shortened: {s}");
}

#[test]
fn working_figure_dances_the_tango_in_fixed_width_frames() {
    let frames: Vec<String> = (0..8).map(|i| App::tango_frame(i * 120)).collect();
    assert!(frames.iter().all(|f| display_width(f) == 3), "{frames:?}");
    assert!(
        frames
            .iter()
            .all(|f| f.chars().all(|c| ('\u{2800}'..='\u{28FF}').contains(&c))),
        "braille cells: {frames:?}"
    );
    assert!(frames.windows(2).any(|w| w[0] != w[1]), "it moves");
    assert_eq!(App::tango_frame(0), App::tango_frame(8 * 120), "loops");
    assert_eq!(
        App::tango_frame(10),
        App::tango_frame(119),
        "holds within a frame"
    );

    let mut app = App::new();
    app.busy = true;
    app.turn_started = Some(std::time::Instant::now());
    app.turn_chars = 14_000;
    let s = app.work_text();
    assert!(
        s.contains("↓14.0k") && s.starts_with('●'),
        "the dot leads the work text: {s}"
    );
    app.busy = false;
    assert_eq!(app.work_text(), App::idle_text());
}

#[test]
fn a_tool_in_flight_drifts_the_band_in_violet_while_the_rule_would_otherwise_stall() {
    use ratatui::{Terminal, backend::TestBackend};
    // the violet band as either palette: truecolor on a terminal that says so, the
    // 256-color stand-ins on one that does not (a CI runner's TERM says nothing)
    let violet: Vec<Color> = [
        Color::Rgb(150, 132, 205),
        Color::Rgb(118, 102, 172),
        Color::Rgb(92, 78, 140),
        Color::Rgb(70, 58, 108),
        Color::Rgb(54, 44, 84),
        Color::Rgb(42, 34, 66),
        Color::Rgb(32, 26, 50),
    ]
    .into_iter()
    .chain(
        [141, 135, 98, 97, 60, 54, 17]
            .into_iter()
            .map(Color::Indexed),
    )
    .collect();
    let mut app = App::new();
    app.busy = true;
    app.turn_started = Some(std::time::Instant::now() - std::time::Duration::from_secs(45));
    app.animations = true;
    // silence for 40 s, nothing running: the rule stalls — no band anywhere
    app.last_output = Some(std::time::Instant::now() - std::time::Duration::from_secs(40));
    assert!(!app.tool_in_flight());
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let count = |t: &Terminal<TestBackend>| {
        t.backend()
            .buffer()
            .content
            .iter()
            .filter(|c| violet.contains(&c.fg))
            .count()
    };
    assert_eq!(count(&term), 0, "stalled: the band is gone");

    // a ⚙ line with its tool id: a command is running — the violet band drifts
    app.push("⚙ bash cargo test", Tone::Muted);
    app.lines.last_mut().unwrap().tool_id = Some("c1".into());
    assert!(app.tool_in_flight());
    term.draw(|f| app.draw(f)).unwrap();
    assert!(count(&term) > 0, "a tool at work: violet on the rule");

    // behind a permission dialog nothing runs yet: back to the stall
    app.permission = Some(Permission {
        request: 1,
        name: "bash".into(),
        detail: "cargo test".into(),
        brief: "runs the tests".into(),
        reason: String::new(),
        rules: Vec::new(),
    });
    assert!(!app.tool_in_flight());
    term.draw(|f| app.draw(f)).unwrap();
    assert_eq!(count(&term), 0, "waiting for the user: no band");

    // the result arrives and clears the id: no tool, and output just came in: the model's cyan runs
    app.permission = None;
    app.lines.last_mut().unwrap().tool_id = None;
    app.last_output = Some(std::time::Instant::now());
    term.draw(|f| app.draw(f)).unwrap();
    assert_eq!(count(&term), 0, "streaming again is cyan, never violet");
}

/// The dot breathes through its shapes by frame — outline, a dot, a fuller one, filled, and
/// back — and only the shape changes: the drawing styles it, so the colour is whatever the
/// band is.
#[test]
fn the_work_dot_breathes_through_its_shapes() {
    let mut app = App::new();
    app.busy = true;
    app.animations = true;
    app.turn_started = Some(std::time::Instant::now());
    let shape = |app: &mut App, frame: u128| {
        app.think_frame = frame;
        app.timed_work_text().chars().next().unwrap()
    };
    // two think frames a shape: ○ ⊙ ◉ ● ◉ ⊙ and round again
    let got: Vec<char> = (0..13)
        .map(|k| shape(&mut app, k * DOT_SHAPE_FRAMES))
        .collect();
    assert_eq!(
        got,
        vec![
            '○', '⊙', '◉', '●', '◉', '⊙', '○', '⊙', '◉', '●', '◉', '⊙', '○'
        ],
        "{got:?}"
    );
    // the rest of the line is untouched: only the first char may differ from the work text
    app.think_frame = 3 * DOT_SHAPE_FRAMES;
    let t = app.timed_work_text();
    let plain = app.work_text();
    assert!(t.starts_with('●'), "{t}");
    assert_eq!(&t[3..], &plain[3..], "only the dot moves: {t} vs {plain}");
    // a steady ● when animations are off, or when the line has no dot at all
    app.animations = false;
    assert_eq!(shape(&mut app, 3 * DOT_SHAPE_FRAMES), '●');
    app.animations = true;
    app.busy = false;
    assert_eq!(app.timed_work_text(), App::idle_text());
    // and the ASCII breath for a font without the circles
    app.busy = true;
    app.ascii = true;
    let got: Vec<char> = (0..6)
        .map(|k| shape(&mut app, k * DOT_SHAPE_FRAMES))
        .collect();
    assert_eq!(got, vec!['.', ':', '*', 'O', '*', ':'], "{got:?}");
}

/// Whatever shape the work text carries, the rule draws that shape — it is the caller's
/// breath, not a fixed glyph — and the width arithmetic counts it as one cell.
#[test]
fn the_rule_draws_the_dot_shape_it_is_given() {
    let plain = ratatui::style::Style::default();
    let flatten = |l: &Line| {
        l.spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect::<String>()
    };
    for dot in ['○', '⊙', '◉', '●'] {
        let work = format!("{dot} running bash · 12s · ↓1.2k");
        let l = App::rule_line(&work, vec![], 60, plain, plain, Some((5, Band::Tool)));
        let t = flatten(&l);
        assert!(t.contains(dot), "{dot} lost: {t}");
        assert_eq!(display_width(&t), 60);
    }
}

#[test]
fn busy_dot_leads_the_work_text() {
    // the phase words are the interface's text: these say what the English is
    with_lang(crate::lang::Lang::En, || {
        let mut app = App::new();
        app.busy = true;
        app.turn_started = None;
        // busy, and nothing has come back yet: that is "connecting"
        assert_eq!(app.work_text(), "● connecting");
    })
}

#[test]
fn the_work_text_names_what_the_turn_is_doing() {
    // the phase words are the interface's text: these say what the English is
    with_lang(crate::lang::Lang::En, || {
        let now = std::time::Instant::now();
        let ago = |s: u64| Some(now - std::time::Duration::from_secs(s));
        let mut app = App::new();
        assert!(app.work_text().contains("idle"));
        app.busy = true;
        app.turn_started = Some(now);
        let phase = |a: &App| a.work_text().split(" · ").next().unwrap().to_string();
        assert_eq!(
            phase(&app),
            "● connecting",
            "no output yet: waiting for the first token"
        );

        // the model's output, by kind
        app.last_output = ago(0);
        app.last_kind = Some(("thinking", now));
        assert_eq!(phase(&app), "● thinking");
        app.last_kind = Some(("text", now));
        assert_eq!(phase(&app), "● responding");
        app.last_kind = Some(("tool_call", now));
        assert_eq!(
            phase(&app),
            "● calling tool",
            "the call's ⚙ line is not there yet"
        );
        app.push("⚙ edit ⚙ src/a.ts".to_string(), Tone::Muted);
        app.lines.last_mut().unwrap().tool_id = Some("c1".into());
        assert_eq!(phase(&app), "● calling edit");

        // half a second of silence with the tool still in flight: running it
        app.last_output = ago(2);
        assert_eq!(phase(&app), "● running edit");
        app.push("⚙ bash cargo test".to_string(), Tone::Muted);
        app.lines.last_mut().unwrap().tool_id = Some("c2".into());
        assert_eq!(
            phase(&app),
            "● running bash +1",
            "the newest by name, and how many more"
        );

        // the model's output outranks a running tool
        app.last_output = ago(0);
        app.last_kind = Some(("thinking", now));
        assert_eq!(phase(&app), "● thinking");
        app.last_output = ago(2);

        // names: an MCP call, a sub-agent
        app.lines.clear();
        app.push("⚙ mcp__github__create_issue ⚙ {}".to_string(), Tone::Muted);
        app.lines.last_mut().unwrap().tool_id = Some("c3".into());
        assert_eq!(phase(&app), "● running github.create_issue");
        app.lines.clear();
        app.push("⚙ task explore ⚙ read".to_string(), Tone::Muted);
        app.lines.last_mut().unwrap().tool_id = Some("c4".into());
        assert_eq!(phase(&app), "● running sub-agent");

        // nothing running: waiting, then silent with its age
        app.lines.clear();
        app.last_output = ago(3);
        assert_eq!(phase(&app), "● waiting");
        app.last_output = ago(12);
        assert_eq!(phase(&app), "● silent 12s");
        // a tool in flight keeps the turn from being called silent
        app.push("⚙ bash sleep 60".to_string(), Tone::Muted);
        app.lines.last_mut().unwrap().tool_id = Some("c5".into());
        assert_eq!(phase(&app), "● running bash");

        // the user's decision outranks everything
        app.permission = Some(Permission {
            request: 1,
            name: "bash".into(),
            detail: "sleep 60".into(),
            brief: "waits a minute".into(),
            reason: String::new(),
            rules: Vec::new(),
        });
        assert_eq!(phase(&app), "● waiting for you");
        app.permission = None;

        // a retry waiting out its backoff — until output comes again
        app.lines.clear();
        app.last_kind = None;
        // the retry was announced 2 s ago; the last output is older than that
        app.last_retry = Some((now - std::time::Duration::from_secs(2), 2, 10));
        app.last_output = ago(5);
        assert_eq!(phase(&app), "● retrying 2/10");
        // output came after the retry was announced: the turn's own phase again
        app.last_output = ago(1);
        assert_eq!(phase(&app), "● waiting");

        // the whole line: phase, elapsed, received
        app.turn_started = Some(now - std::time::Duration::from_secs(65));
        app.turn_chars = 1234;
        assert!(
            app.work_text().starts_with("● waiting · 1m05s · ↓"),
            "{}",
            app.work_text()
        );

        // tool names as the work text spells them
        assert_eq!(
            App::tool_label("mcp__linear__list_issues"),
            "linear.list_issues"
        );
        assert_eq!(App::tool_label("task"), "sub-agent");
        assert_eq!(App::tool_label("bash"), "bash");
        assert_eq!(App::tool_label("?"), "tool");
    })
}

#[test]
fn the_work_text_names_the_phase_in_the_interface_language() {
    use std::time::Duration;
    let now = std::time::Instant::now();
    let phase = |a: &App| a.work_text().split(" · ").next().unwrap().to_string();
    // Chinese: the same phases, with the tool's own name left as it is
    with_lang(crate::lang::Lang::Zh, || {
        let mut app = App::new();
        assert_eq!(app.work_text(), "空闲", "idle, in Chinese");
        app.busy = true;
        app.turn_started = Some(now);
        assert_eq!(phase(&app), "● 连接中");
        app.last_output = Some(now);
        app.last_kind = Some(("thinking", now));
        assert_eq!(phase(&app), "● 思考中");
        app.last_kind = Some(("text", now));
        assert_eq!(phase(&app), "● 回复中");
        app.last_kind = Some(("tool_call", now));
        assert_eq!(phase(&app), "● 调用 工具", "no ⚙ line yet");
        app.push("⚙ edit ⚙ src/a.ts".to_string(), Tone::Muted);
        app.lines.last_mut().unwrap().tool_id = Some("c1".into());
        assert_eq!(phase(&app), "● 调用 edit");
        app.last_output = Some(now - Duration::from_secs(2));
        assert_eq!(phase(&app), "● 运行 edit");
        app.push("⚙ bash cargo test".to_string(), Tone::Muted);
        app.lines.last_mut().unwrap().tool_id = Some("c2".into());
        assert_eq!(phase(&app), "● 运行 bash +1");
        app.lines.clear();
        app.push("⚙ task explore ⚙ read".to_string(), Tone::Muted);
        app.lines.last_mut().unwrap().tool_id = Some("c4".into());
        assert_eq!(phase(&app), "● 运行 子代理");
        app.lines.clear();
        app.last_output = Some(now - Duration::from_secs(3));
        assert_eq!(phase(&app), "● 等待中");
        app.last_output = Some(now - Duration::from_secs(12));
        assert_eq!(phase(&app), "● 12秒无输出");
        app.permission = Some(Permission {
            request: 1,
            name: "bash".into(),
            detail: "sleep 60".into(),
            brief: "waits a minute".into(),
            reason: String::new(),
            rules: Vec::new(),
        });
        assert_eq!(phase(&app), "● 等你确认");
        app.permission = None;
        app.last_kind = None;
        app.last_retry = Some((now - Duration::from_secs(2), 2, 10));
        app.last_output = Some(now - Duration::from_secs(5));
        assert_eq!(phase(&app), "● 重试 2/10");

        // the whole line, and a narrow rule: the counter and the timer go, the dot and
        // the phase stay (Chinese is double width — the shedding counts in cells)
        app.last_retry = None;
        app.last_output = Some(now - Duration::from_secs(3));
        app.turn_started = Some(now - Duration::from_secs(65));
        app.turn_chars = 1234;
        let work = app.work_text();
        assert!(work.starts_with("● 等待中 · 1m05s · ↓"), "{work}");
        let plain = Style::default();
        let text = |w: usize| -> String {
            App::rule_line(&work, vec![], w, plain, plain, None)
                .spans
                .iter()
                .map(|s| s.content.to_string())
                .collect()
        };
        assert!(text(30).starts_with("─ ● 等待中 · 1m05s · ↓1.2k "));
        assert!(
            text(20).starts_with("─ ● 等待中 · 1m05s "),
            "the counter goes first: {}",
            text(20)
        );
        assert!(
            text(12).starts_with("─ ● 等待中 "),
            "then the timer: {}",
            text(12)
        );
        assert!(
            text(5).starts_with("─ ● "),
            "the dot stays to the last: {}",
            text(5)
        );

        // idle in a {work} is never clipped into a stub, in either language
        app.busy = false;
        app.turn_started = None;
        assert!(App::is_idle(&app.work_text()) && App::is_idle("idle"));
        app.statusline = Some("{work}".into());
        assert!(
            app.status_segments_text_at(20).ends_with(" 空闲 "),
            "wide enough: {}",
            app.status_segments_text_at(20)
        );
        let tight = app.status_segments_text_at(4);
        assert!(
            !tight.contains('空') && !tight.contains('闲'),
            "too narrow: dropped whole, never cut: {tight:?}"
        );
    });
    // English: the same, with the interface set to it — auto is tested in lang.rs
    with_lang(crate::lang::Lang::En, || {
        let app = App::new();
        assert_eq!(app.work_text(), "idle");
        assert_eq!(App::tool_label("task"), "sub-agent");
        assert_eq!(App::tool_label("?"), "tool");
    });
}

#[test]
fn a_narrow_rule_keeps_the_phase_and_drops_the_counter_then_the_timer() {
    let plain = Style::default();
    let text = |w: usize| -> String {
        App::rule_line(
            "● running bash · 12s · ↓1.2k",
            vec![],
            w,
            plain,
            plain,
            None,
        )
        .spans
        .iter()
        .map(|s| s.content.to_string())
        .collect()
    };
    assert!(text(40).starts_with("─ ● running bash · 12s · ↓1.2k "));
    assert!(
        text(24).starts_with("─ ● running bash · 12s "),
        "the counter goes first: {}",
        text(24)
    );
    assert!(
        text(18).starts_with("─ ● running bash "),
        "then the timer: {}",
        text(18)
    );
}

#[test]
fn the_band_shows_the_model_first_then_a_tool_then_waiting_then_silence() {
    use std::time::Duration;
    let s = |ms: u64, tool: bool| band_state(Duration::from_millis(ms), tool);
    // the model's output outranks everything, for half a second after it arrived
    assert_eq!(s(100, false), Band::Streaming, "output just arrived: runs");
    assert_eq!(
        s(100, true),
        Band::Streaming,
        "output and a tool both: the model wins"
    );
    // a tool in flight keeps the band drifting, in its own colour, however long it takes
    assert_eq!(s(3_000, true), Band::Tool);
    assert_eq!(
        s(40_000, true),
        Band::Tool,
        "a 40 s command: still drifting"
    );
    // without one, the rule waits for ten seconds and then calls it a stall
    assert_eq!(s(3_000, false), Band::Waiting);
    assert_eq!(
        s(11_000, false),
        Band::Stalled,
        "a permission wait: silence"
    );
    assert_eq!(Band::Streaming.speed(), 2);
    assert_eq!(Band::Tool.speed(), 1);
    assert_eq!(Band::Waiting.speed(), 1);
    assert_eq!(Band::Stalled.speed(), 0);
    // the band: head brightest, a fading trail to its left, wrapping
    // (truecolor or the 256-color fallback, the band shape is the same)
    let head = sweep_color(10, 10, 40, Band::Streaming).unwrap();
    let trail = sweep_color(7, 10, 40, Band::Streaming).unwrap();
    assert_ne!(head, trail);
    assert!(
        sweep_color(11, 10, 40, Band::Streaming).is_none(),
        "nothing ahead of the head"
    );
    assert!(
        sweep_color(38, 1, 40, Band::Streaming).is_some(),
        "the trail wraps"
    );
    assert!(
        sweep_color(10, 10, 40, Band::Stalled).is_none(),
        "stalled: no band"
    );
    // a tool's band has the same shape in another colour: violet, never the cyan
    assert_ne!(
        sweep_color(10, 10, 40, Band::Tool),
        sweep_color(10, 10, 40, Band::Waiting)
    );
    assert!(sweep_color(10, 10, 40, Band::Tool).is_some());
    assert!(sweep_color(11, 10, 40, Band::Tool).is_none());
    // a stalled rule greys the dot; it still reads the same text
    let plain = Style::default();
    let live = Style::default().fg(Color::Green);
    let l = App::rule_line(
        "● 12s · ↓1.0k",
        vec![],
        40,
        plain,
        live,
        Some((5, Band::Stalled)),
    );
    let dot = l.spans.iter().find(|s| s.content == "●").unwrap();
    assert_eq!(dot.style, plain, "stalled dot drops the live color");
    let t: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(t.starts_with("─ ● 12s · ↓1.0k ─"), "{t}");
    assert_eq!(display_width(&t), 40);
    // live: the dot is steady bold live color
    let l = App::rule_line("● 12s", vec![], 30, plain, live, Some((5, Band::Waiting)));
    let dot = l.spans.iter().find(|s| s.content == "●").unwrap();
    assert_eq!(dot.style.fg, Some(Color::Green));
    let t: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(
        display_width(&t),
        30,
        "the band never changes the width: {t}"
    );
}

#[test]
fn animations_off_keeps_the_rule_text_but_drops_the_motion() {
    // the rule's phase word is the interface's text: the row is found by its English
    with_lang(crate::lang::Lang::En, || {
        use ratatui::{Terminal, backend::TestBackend};
        let mut serve = Serve::mock();
        let mut app = App::new();
        assert!(app.animations, "on by default");
        app.run_slash("/animations off", &mut serve);
        assert!(!app.animations);
        let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        assert_eq!(sent["cmd"], "set_animations");
        assert_eq!(sent["animations"], false);
        app.busy = true;
        app.turn_started = None;
        let mut term = Terminal::new(TestBackend::new(60, 12)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let buf = term.backend().buffer().clone();
        let row: Vec<_> = (0..12)
            .map(|y| (0..60).map(|x| buf[(x, y)].clone()).collect::<Vec<_>>())
            .find(|r| {
                r.iter()
                    .map(|c| c.symbol())
                    .collect::<String>()
                    .starts_with("╭ ● connecting")
            })
            .expect("busy rule row");
        // no band: every dash after the text shares one style
        let dashes: Vec<_> = row.iter().skip(12).filter(|c| c.symbol() == "─").collect();
        assert!(
            dashes.windows(2).all(|w| w[0].fg == w[1].fg),
            "no sweep when off"
        );
        app.run_slash("/animations", &mut serve);
        assert!(app.animations, "bare command toggles back on");
        app.run_slash("/animations maybe", &mut serve);
        assert!(app.animations, "bad arg changes nothing");
    })
}

#[test]
fn splash_wordmark_showcases_until_the_first_message() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    app.push(
        "tango serve · session 1234abcd · 20 tools · /help",
        Tone::Muted,
    );
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    fn text(t: &mut ratatui::Terminal<ratatui::backend::TestBackend>) -> String {
        let buffer = t.backend().buffer();
        (0..24usize)
            .map(|y| {
                (0..80usize)
                    .map(|x| buffer[(x as u16, y as u16)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    terminal.draw(|f| app.draw(f)).unwrap();
    let s = text(&mut terminal);
    assert!(s.contains('█'), "the wordmark's block letters: {s}");
    // centered and tight: the top row spans the 26-column wordmark only
    let top = s.lines().find(|l| l.contains('█')).unwrap();
    let first = top.find('█').unwrap();
    let last = top.rfind('█').unwrap() + '█'.len_utf8();
    let span = top[first..last].chars().count();
    assert!(span <= 26, "letters sit one space apart: {top:?}");
    assert_eq!(
        top[..first].chars().count(),
        (80 - 26) / 2,
        "centered: {top:?}"
    );
    let flat: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(flat.contains("输入问题开始"), "the hint line: {s}");
    // a user message replaces the splash with the normal chat
    app.push_user("开始干活");
    terminal.draw(|f| app.draw(f)).unwrap();
    let s2 = text(&mut terminal);
    let flat2: String = s2.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(!flat2.contains("输入问题开始"), "splash gone: {s2}");
    assert!(flat2.contains("开始干活"), "chat instead: {s2}");
}

#[test]
fn wordmark_stays_at_the_top_of_the_chat_after_the_first_message() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    app.push_user("演示一下这个功能");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let rows = screen_rows(&mut terminal);
    let chat_y = app.chat_area.y as usize;
    // the wordmark: 5 rows of block letters at the very top of the chat …
    for r in 0..5 {
        let row = &rows[chat_y + r];
        assert!(row.contains('█'), "wordmark row {r}: {row:?}");
        assert!(
            !row.contains("演示"),
            "the prompt comes after the wordmark: {row:?}"
        );
    }
    // … centered like the splash, …
    let top = &rows[chat_y];
    assert_eq!(
        top.chars().take_while(|c| *c == ' ').count(),
        (80 - 26) / 2,
        "centered: {top:?}"
    );
    // … then blank padding (the chat is bottom-anchored) …
    assert!(
        rows[chat_y + 5].trim().is_empty(),
        "pad under the wordmark: {:?}",
        &rows[chat_y..chat_y + 8]
    );
    // … and the first message on the chat's last row, so the two share the screen
    let last = app.chat_area.bottom() as usize - 1;
    let tail: String = rows[last - 2..=last]
        .concat()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(
        tail.contains("演示一下这个功能"),
        "first message's bubble at the bottom: {:?}",
        &rows[last - 2..=last]
    );
    // the splash's guide lines are gone; the chat is what scrolls
    let flat: String = rows
        .concat()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(!flat.contains("输入问题开始"), "hint gone: {flat}");
    // it is one chat line of 5 rows, first in the chat, and not a saved line
    let lines = app.chat_lines();
    assert!(lines[0].wordmark);
    assert_eq!(lines[0].text.lines().count(), 5);
    assert!(lines[1].text.contains("演示一下这个功能"));
    assert!(
        app.lines.iter().all(|l| !l.wordmark),
        "never in the saved lines"
    );

    // clicking the wordmark does nothing (it is decoration)
    app.chat_press(0, 40);
    app.chat_release(0, 0, 40);
    assert!(app.prompt_menu.is_none());
    assert!(app.viewer.is_none());

    // it scrolls away with the chat
    app.push("回答".to_string(), Tone::Text);
    terminal.draw(|f| app.draw(f)).unwrap();
    assert!(app.chat_rows.iter().filter(|r| r.wordmark).count() >= 5);
}

#[test]
fn wordmark_leaves_the_chat_on_short_or_narrow_terminals_and_before_the_first_message() {
    use ratatui::{Terminal, backend::TestBackend};
    // short terminal (19 rows): the rows go to the conversation
    let mut app = App::new();
    app.push_user("你好");
    let mut terminal = Terminal::new(TestBackend::new(80, 19)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    assert!(!app.chat_lines().iter().any(|l| l.wordmark), "too short");
    let rows = screen_rows(&mut terminal);
    assert!(
        !rows.concat().contains('█'),
        "no wordmark rows on a 19-row terminal"
    );

    // narrow terminal (29 columns): the wordmark would not fit
    let mut app = App::new();
    app.push_user("你好");
    let mut terminal = Terminal::new(TestBackend::new(29, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    assert!(!app.chat_lines().iter().any(|l| l.wordmark), "too narrow");

    // before the first message the splash (not the chat) carries the wordmark
    let mut app = App::new();
    app.push("tango serve · session 1234abcd", Tone::Muted);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    assert!(
        !app.chat_lines().iter().any(|l| l.wordmark),
        "splash, not chat"
    );
}

#[test]
fn splash_stays_with_startup_notices_listed_under_it() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push(
        "tango serve · session 1234abcd · 20 tools · /help",
        Tone::Muted,
    );
    app.frame(
            json!({"type": "notice", "text": "⚠ 另一个 tango 会话正在此目录运行（pid 1）— 建议在不同 worktree 里并行"}),
            &mut serve,
        );
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    fn rows(t: &ratatui::Terminal<ratatui::backend::TestBackend>) -> Vec<String> {
        let b = t.backend().buffer();
        (0..24u16)
            .map(|y| {
                (0..80u16)
                    .map(|x| b[(x, y)].symbol())
                    .collect::<String>()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect()
            })
            .collect()
    }
    let flat =
        |r: &[String]| -> String { r.concat().chars().filter(|c| !c.is_whitespace()).collect() };
    terminal.draw(|f| app.draw(f)).unwrap();
    let r = rows(&terminal);
    assert!(flat(&r).contains('█'), "wordmark still shown: {r:?}");
    assert!(
        flat(&r).contains("另一个tango会话正在此目录运行"),
        "notice visible: {r:?}"
    );
    let hint = r.iter().position(|l| l.contains("输入问题开始")).unwrap();
    let warn = r.iter().position(|l| l.contains('⚠')).unwrap();
    assert!(warn > hint, "notice sits under the hint: {r:?}");
    // the first message ends the splash; the notice stays in the chat
    app.push_user("开始干活");
    terminal.draw(|f| app.draw(f)).unwrap();
    let r = rows(&terminal);
    assert!(!flat(&r).contains("输入问题开始"), "splash gone: {r:?}");
    assert!(
        flat(&r).contains("另一个tango会话正在此目录运行"),
        "notice kept: {r:?}"
    );
}

#[test]
fn jump_pill_sits_centered_above_the_input_and_shrinks_on_narrow_screens() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    for n in 0..40 {
        app.push(format!("line-{n:02}"), Tone::Text);
    }
    app.unread_rows = 3;
    app.scroll_back = 5;
    let row_text = |t: &Terminal<TestBackend>, y: u16, w: u16| {
        let b = t.backend().buffer();
        (0..w).map(|x| b[(x, y)].symbol()).collect::<String>()
    };
    for w in [80u16, 30, 14] {
        let mut terminal = Terminal::new(TestBackend::new(w, 16)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let a = app.jump_area;
        assert_eq!(a.height, 1);
        assert_eq!(
            a.y,
            app.input_area.y - 1,
            "its own row right above the input"
        );
        assert!(
            (a.x + a.width / 2).abs_diff(w / 2) <= 1,
            "centered at width {w}: {a:?}"
        );
        assert!(a.width <= w, "fits width {w}");
        let text = row_text(&terminal, a.y, w);
        assert!(text.contains("↓"), "pill drawn at width {w}: {text}");
        // the chat row above it is untouched conversation text
        assert!(
            row_text(&terminal, a.y - 1, w).starts_with("line-"),
            "no overlay"
        );
    }
    // clicking it goes back to the bottom and the pill disappears
    let mut terminal = Terminal::new(TestBackend::new(30, 16)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let a = app.jump_area;
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: a.x + 1,
            row: a.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    terminal.draw(|f| app.draw(f)).unwrap();
    assert_eq!(app.scroll_back, 0);
    assert_eq!(app.jump_area, Rect::default(), "no pill at the bottom");
    assert!(row_text(&terminal, app.input_area.y - 1, 30).starts_with("line-"));
}

#[test]
fn scrolled_up_header_names_the_prompt_above_and_click_jumps_to_it() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push_user("first question");
    for i in 0..30 {
        app.push(format!("answer one line {i}"), Tone::Text);
    }
    app.push_user("second question");
    for i in 0..30 {
        app.push(format!("answer two line {i}"), Tone::Text);
    }
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    let screen = |t: &Terminal<TestBackend>| {
        let b = t.backend().buffer();
        (0..b.area.height)
            .map(|y| {
                (0..b.area.width)
                    .map(|x| b[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
    };

    terminal.draw(|f| app.draw(f)).unwrap();
    // following the bottom with the second prompt out of view: the header names it
    // anyway — that is the "long reply pushed the prompt away" case
    let top = &screen(&terminal)[app.chat_area.y as usize];
    assert!(
        top.contains("second question"),
        "following the bottom, out-of-sight prompt still gets the header: {top}"
    );

    // with the prompt still in view (short conversation): no header — it would
    // only cover the first row of the chat for nothing
    let mut short = App::new();
    short.push_user("hello there");
    short.push("reply line one", Tone::Text);
    let mut t2 = Terminal::new(TestBackend::new(80, 20)).unwrap();
    t2.draw(|f| short.draw(f)).unwrap();
    assert!(short.prompt_header.is_none(), "prompt on screen: no header");

    // scroll into answer two: header still names the second prompt
    app.scroll_back = 10;
    terminal.draw(|f| app.draw(f)).unwrap();
    let top = &screen(&terminal)[app.chat_area.y as usize];
    assert!(
        top.contains("second question") && top.replace(' ', "").contains("点击跳到"),
        "{top}"
    );

    // further up into answer one: it changes to the first prompt
    app.scroll_back = 45;
    terminal.draw(|f| app.draw(f)).unwrap();
    let top = &screen(&terminal)[app.chat_area.y as usize];
    assert!(top.contains("first question"), "{top}");

    // click it: the prompt itself shows right below the header, header goes away
    let (area, _) = app.prompt_header.unwrap();
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 2,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    terminal.draw(|f| app.draw(f)).unwrap();
    let rows = screen(&terminal);
    let at = rows
        .iter()
        .position(|r| r.contains("❯ first question"))
        .expect("prompt visible");
    assert!(
        at <= app.chat_area.y as usize + 2,
        "prompt lands at the top, row {at}"
    );
    assert!(
        app.scroll_back > 0,
        "still scrolled up, not jumped to bottom"
    );
}

#[test]
fn scrolled_header_skips_filler_prompts_and_names_the_substantive_one() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    // one substantive prompt with a long answer, then the bare "continue" the user
    // types after a dropped connection: the header must name the first, not the second
    app.push_user("把订单服务的支付重试逻辑重构一下");
    for i in 0..30 {
        app.push(format!("answer one line {i}"), Tone::Text);
    }
    app.push_user("继续");
    for i in 0..30 {
        app.push(format!("answer two line {i}"), Tone::Text);
    }
    let mut terminal = Terminal::new(TestBackend::new(120, 20)).unwrap();
    let screen = |t: &Terminal<TestBackend>| {
        let b = t.backend().buffer();
        (0..b.area.height)
            .map(|y| {
                (0..b.area.width)
                    .map(|x| b[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
    };
    terminal.draw(|f| app.draw(f)).unwrap();
    // following the bottom: the newest prompt is "继续" — filler — and it is out of
    // view; the header names the substantive prompt instead, without any scrolling
    // (CJK glyphs render spaced in the test buffer, so match on the spaced form)
    let top = &screen(&terminal)[app.chat_area.y as usize];
    let tight: String = top.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        tight.contains("重构"),
        "header names the real prompt at the bottom: {top}"
    );
    assert!(!tight.contains("继续"), "{top}");
    // scrolled into answer two: the newest prompt above the view is "继续" — filler —
    // so the header names the substantive prompt instead
    app.scroll_back = 10;
    terminal.draw(|f| app.draw(f)).unwrap();
    let top = &screen(&terminal)[app.chat_area.y as usize];
    let tight: String = top.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        tight.contains("重构"),
        "header names the real prompt: {top}"
    );
    assert!(!tight.contains("继续"), "{top}");
    // scrolled into answer one (the filler is below the view now): header is that answer's
    // prompt, still the substantive one — and clicking lands on it
    app.scroll_back = 45;
    terminal.draw(|f| app.draw(f)).unwrap();
    let top = &screen(&terminal)[app.chat_area.y as usize];
    let tight: String = top.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(tight.contains("重构"), "{top}");
    // click the header while following the bottom (scroll_back = 0): the view
    // jumps to the prompt it names
    app.scroll_back = 0;
    terminal.draw(|f| app.draw(f)).unwrap();
    let (area, back) = app.prompt_header.expect("header at the bottom");
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 2,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut Serve::mock(),
    );
    assert_eq!(app.scroll_back, back, "click jumps to the named prompt");
}

#[test]
fn filler_prompts_are_recognized_and_substantive_ones_are_not() {
    for text in [
        "继续",
        "继续！",
        "继续吧",
        "continue",
        "Continue",
        "go on",
        "GO",
        "y",
        "yes",
        "ok",
        "接着做",
        "往下继续",
    ] {
        assert!(App::is_filler_prompt(text), "filler: {text}");
    }
    for text in [
        "继续修一下登录的 bug",
        "continue with the refactor",
        "把订单服务的支付重试逻辑重构一下",
        "go deep on this one",
        "y 是什么意思",
        "继续吗?",
    ] {
        assert!(!App::is_filler_prompt(text), "not filler: {text}");
    }
}

#[test]
fn prompt_header_text_strips_the_marker_and_skips_the_fold_notice() {
    assert_eq!(App::prompt_header_text("❯ 继续").as_deref(), Some("继续"));
    // a multi-line prompt's rows are joined with ⏎, so the first row carries it all
    assert_eq!(
        App::prompt_header_text("❯ 第一行 ⏎ 第二行").as_deref(),
        Some("第一行 ⏎ 第二行")
    );
    // a collapsed long prompt stores its first line as the fold notice: the header
    // names the prompt, not the notice
    let mut app = App::new();
    let long = (1..=30)
        .map(|n| format!("line-{n}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.push_user(&long);
    let text = app.lines.last().unwrap().text.clone();
    assert_eq!(App::prompt_header_text(&text), None, "notice names nothing");
}

#[test]
fn double_clicking_the_input_chip_opens_the_image() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let img = temp_image("inputclick");
    app.insert_paste(&img);
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    // chip sits on the first input text row; click inside the label
    let row = app.input_area.y + 1;
    let click = |app: &mut App, serve: &mut Serve| {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            app.handle(
                Event::Mouse(crossterm::event::MouseEvent {
                    kind,
                    column: 2,
                    row,
                    modifiers: KeyModifiers::NONE,
                }),
                serve,
            );
        }
    };
    let opened = |app: &App| {
        app.lines
            .iter()
            .any(|l| l.text.contains(&format!("打开图片 {img}")))
    };
    click(&mut app, &mut serve);
    assert!(!opened(&app), "one click does not open it");
    click(&mut app, &mut serve);
    assert!(
        opened(&app),
        "a double-click opens the image, like a chat chip"
    );
    assert_eq!(
        app.input_sel.map(|(a, b)| b - a).unwrap_or(0),
        0,
        "and selects nothing"
    );
    let _ = std::fs::remove_file(&img);
}

#[test]
fn clicking_a_chat_chip_opens_the_image() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let img = temp_image("chatclick");
    app.insert_paste(&img); // registers image #1
    app.clear_input();
    app.push_user("[图片 #1] 这是什么？");
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    // locate the chip row and the label's display column within it
    let g = app
        .chat_rows
        .iter()
        .position(|r| r.text.contains("[图片 #1]"))
        .expect("chip row drawn");
    let row_text = &app.chat_rows[g].text;
    let label_char = row_text.find("[图片 #1]").unwrap();
    let col: usize = row_text[..label_char]
        .chars()
        .map(|c| display_width(&c.to_string()))
        .sum();
    let term_row = app.chat_area.y + (g - app.chat_scroll_offset) as u16;
    // the user line renders as a right-positioned bubble: add its indent + pad
    let bubble = app.chat_rows[g].x as usize + 2 * usize::from(app.chat_rows[g].user);
    // chips open on double-click (two press+release pairs), like file paths
    for _ in 0..2 {
        app.handle(
            Event::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: (col + 1 + bubble) as u16,
                row: term_row,
                modifiers: KeyModifiers::NONE,
            }),
            &mut serve,
        );
        app.handle(
            Event::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: (col + 1 + bubble) as u16,
                row: term_row,
                modifiers: KeyModifiers::NONE,
            }),
            &mut serve,
        );
    }
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: (col + 1 + bubble) as u16,
            row: term_row,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains(&format!("打开图片 {img}"))),
        "chat chip click opened the image"
    );
    let _ = std::fs::remove_file(&img);
}

#[test]
fn session_switch_resets_image_ids() {
    let mut app = App::new();
    let img = temp_image("reset");
    app.insert_paste(&img);
    assert_eq!(app.images.len(), 1);
    app.switch_session(None);
    assert!(app.images.is_empty());
    assert_eq!(app.next_image, 1);
    let _ = std::fs::remove_file(&img);
}

#[test]
fn typed_image_path_collapses_to_chip_at_separator() {
    let mut app = App::new();
    let dir = std::env::temp_dir().join("tango-typed-img");
    std::fs::create_dir_all(&dir).unwrap();
    let img = dir.join("shot.png");
    std::fs::write(&img, b"x").unwrap();
    // type the path char by char (no bracketed paste), then a space
    for c in format!("{}", img.display()).chars() {
        app.insert_char(c);
    }
    // before the separator it is still plain text
    assert!(app.rendered_input().text.contains("shot.png"));
    app.insert_char(' ');
    let rendered = app.rendered_input().text;
    assert!(
        rendered.contains("[图片 #1] "),
        "chip after separator: {rendered}"
    );
    assert!(!rendered.contains(".png"), "raw path collapsed: {rendered}");
    // submit: the upload rides along, chat line shows the marker not the path
    let mut serve = Serve::mock();
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["images"][0], json!(img.display().to_string()));
    assert!(sent["text"].to_string().contains("[图片 #1]"));
    assert!(!sent["text"].to_string().contains(".png"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bare_image_token_at_submit_still_uploads_via_sweep() {
    let mut app = App::new();
    let dir = std::env::temp_dir().join("tango-sweep-img");
    std::fs::create_dir_all(&dir).unwrap();
    let img = dir.join("final.png");
    std::fs::write(&img, b"x").unwrap();
    // typed WITHOUT a trailing separator — only the submit sweep catches it
    for c in format!("看这张 {}", img.display()).chars() {
        app.insert_char(c);
    }
    let (text, images) = app.take_submission();
    assert_eq!(images, vec![img.display().to_string()]);
    assert!(text.contains("[图片 1]"));
    assert!(!text.contains(".png"));
    let _ = std::fs::remove_dir_all(&dir);
}
