use super::*;

#[test]
fn bubble_mode_wraps_border_rows_and_maps() {
    // width 40: the bubble wraps text at 36 (2 border/pad columns each side)
    let texts = vec!["一二三四五六七八九十壹贰".to_string()];
    let flags = vec![true];
    let rows = wrap_chat_rows_mixed(&texts, 40, &flags, &[], &[], true);
    assert!(
        rows.iter()
            .filter(|r| r.user)
            .all(|r| display_width(&r.text) <= 36),
        "text wraps inside the border frame"
    );
    let mut rows = rows;
    layout_user_bubbles(&mut rows, &flags, 40, true);
    let first = rows.first().unwrap();
    assert!(first.border, "opens with a top border row");
    assert!(
        rows.last().unwrap().border,
        "closes with a bottom border row"
    );
    let x = rows.iter().find(|r| r.user).unwrap().x;
    assert!(x >= 2, "frame sits right of the margin: {x}");
    // mapping: interior starts at x + 2 (│ + space)
    let mut app = App::new();
    app.chat_inner_w = 40;
    app.chat_scroll_offset = 0;
    app.chat_rows = rows;
    let g = app
        .chat_rows
        .iter()
        .position(|r| r.user && !r.border)
        .unwrap() as u16;
    let hit = app.chat_line_hit(g, x as u16 + 2, 0).map(|(_, _, i)| i);
    assert_eq!(hit, Some(0), "first interior column maps to char 0");
    // border rows never leak into copied text
    app.sel_anchor_pos = Some((0, 0));
    app.sel_end_pos = Some((g, x as u16 + 4));
    let sel = app.selected_text(0).unwrap();
    assert!(sel.starts_with("一"), "borders excluded: {sel:?}");
    assert!(
        !sel.contains("\n\n"),
        "no blank lines from border rows: {sel:?}"
    );
}

#[test]
fn adjacent_and_multiline_user_messages_get_exactly_one_frame_each() {
    // two adjacent user lines + one wrapping user line: every user line gets
    // exactly one top and one bottom border, nothing nested
    let texts = vec![
        "第一句".to_string(),
        "第二句".to_string(),
        "一二三四五六七八九十一二三四五六七八".to_string(),
    ];
    let flags = vec![true, true, true];
    let mut rows = wrap_chat_rows_mixed(&texts, 24, &flags, &[], &[], true);
    layout_user_bubbles(&mut rows, &flags, 24, true);
    let borders = rows.iter().filter(|r| r.border).count();
    let text_rows = rows.iter().filter(|r| r.user && !r.border).count();
    assert_eq!(
        borders, 6,
        "3 user lines → 3 frames → 6 border rows, got layout: {rows:?}"
    );
    assert_eq!(
        text_rows, 4,
        "wrapped third line takes 2 rows at width 24-4-margin"
    );
    // every user line's group starts with a top border and ends with a bottom
    for (li, _) in texts.iter().enumerate() {
        let group: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.line == li)
            .map(|(i, _)| i)
            .collect();
        assert!(
            rows[group[0]].border && rows[*group.last().unwrap()].border,
            "line {li} not fully framed: {rows:?}"
        );
    }
}

#[test]
fn bubble_toggle_redraws_after_off_on_cycle() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/bubble off", &mut serve);
    app.push_user("第一句");
    app.run_slash("/bubble", &mut serve); // toggle back on
    app.push_user("第二句");
    {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }
    let row = app
        .chat_rows
        .iter()
        .find(|r| r.user && r.text.contains("第二句"))
        .expect("second user row");
    assert!(
        row.x > 0,
        "after toggling back on the bubble is right-positioned"
    );
    assert!(
        app.chat_rows.iter().any(|r| r.border),
        "frame rows present again"
    );
}

#[test]
fn bubble_mode_toggles_between_right_and_fullwidth_left() {
    let mut rows = wrap_chat_rows(&["用户的一句话".to_string(), "agent 回复".to_string()], 40);
    let flags = vec![true, false];
    layout_user_bubbles(&mut rows, &flags, 40, true);
    assert!(
        rows[0].user && rows[0].x > 0,
        "default: right-positioned bubble"
    );
    let mut rows = wrap_chat_rows(&["用户的一句话".to_string()], 40);
    layout_user_bubbles(&mut rows, &[true], 40, false);
    assert!(
        rows[0].user && rows[0].x == 0,
        "claude-code mode: full-width, left, still user-styled"
    );
    // the slash command flips it and persists through serve
    let mut app = App::new();
    let mut serve = Serve::mock();
    assert!(app.user_bubble, "default is the right bubble");
    app.run_slash("/bubble off", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "set_bubble");
    assert_eq!(sent["bubble"], false);
    assert!(!app.user_bubble);
    app.run_slash("/bubble", &mut serve);
    assert!(app.user_bubble, "bare /bubble toggles back on");
}

#[test]
fn dragging_in_the_input_box_selects_and_copies_that_text() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.input = "hello brave world".chars().collect();
    app.cursor = app.input.len();
    input_screen(&mut app, 40, 12);
    let y = app.input_text_top(); // first draft row inside the block
    let x0 = INPUT_X;
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        x0 + 6,
        y,
    );
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Drag(MouseButton::Left),
        x0 + 11,
        y,
    );
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Up(MouseButton::Left),
        x0 + 11,
        y,
    );
    assert_eq!(app.input_sel, Some((6, 11)));
    assert_eq!(app.input_raw_text(6, 11), "brave");
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t == "已复制 5 个字符到剪贴板")
    );
    // the selection stays highlighted until the next key
    let b = {
        use ratatui::{Terminal, backend::TestBackend};
        let mut t = Terminal::new(TestBackend::new(40, 12)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        t.backend().buffer().clone()
    };
    use ratatui::style::Modifier;
    let rev = |x: u16| b[(x0 + x, y)].modifier.contains(Modifier::REVERSED);
    assert!(!rev(5) && rev(6) && rev(10) && !rev(11));
    app.key(KeyCode::Char('x').into(), &mut serve);
    assert_eq!(app.input_sel, None);
}

#[test]
fn clicking_in_the_input_box_moves_the_cursor_there() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.input = "第一行\nabc 中文".chars().collect();
    app.cursor = app.input.len();
    input_screen(&mut app, 40, 12);
    let y = app.input_text_top();
    let click = |app: &mut App, serve: &mut Serve, x: u16, y: u16| {
        app.input_last_click = None; // separate clicks, never a double-click
        mouse(app, serve, MouseEventKind::Down(MouseButton::Left), x, y);
        mouse(app, serve, MouseEventKind::Up(MouseButton::Left), x, y);
    };
    click(&mut app, &mut serve, INPUT_X + 3, y); // right half of 一 (columns 2-3)
    assert_eq!(app.cursor, 1);
    click(&mut app, &mut serve, INPUT_X + 5, y + 1); // the 中 after "abc "
    assert_eq!(app.cursor, 8);
    click(&mut app, &mut serve, INPUT_X + 30, y); // past the end of row 1
    assert_eq!(app.cursor, 3, "before the newline");
    assert_eq!(app.input_sel, None);
    assert!(app.toast.is_none(), "a click copies nothing");
}

#[test]
fn double_click_in_the_input_box_selects_all_and_copies_the_raw_text() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.input = "see ".chars().collect();
    app.cursor = app.input.len();
    app.insert_paste("line one\nline two\nline three");
    let screen = input_screen(&mut app, 60, 12);
    let y = app.input_text_top();
    // a wide character takes two cells: the second is blank in the buffer
    assert!(
        screen[y as usize].replace(' ', "").contains("[粘贴文本#"),
        "{screen:#?}"
    );
    for _ in 0..2 {
        mouse(
            &mut app,
            &mut serve,
            MouseEventKind::Down(MouseButton::Left),
            2,
            y,
        );
        mouse(
            &mut app,
            &mut serve,
            MouseEventKind::Up(MouseButton::Left),
            2,
            y,
        );
    }
    let total = app.rendered_input().text.chars().count();
    assert_eq!(app.input_sel, Some((0, total)), "everything is selected");
    let raw: String = app.input.iter().collect();
    assert!(raw.contains("line three"));
    let n = raw.chars().filter(|c| *c != '\n').count();
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| *t == format!("已复制 {n} 个字符到剪贴板")),
        "the paste label expands to the full text on the clipboard"
    );
}

#[test]
fn ctrl_c_clears_text_first_and_interrupts_only_an_empty_input() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.input = "draft".chars().collect();
    app.cursor = 5;
    app.key(KeyCode::Char('c').into(), &mut serve);
    assert_eq!(
        app.input.iter().collect::<String>(),
        "draftc",
        "plain c just types"
    );
    let ctrl_c = crossterm::event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    app.key(ctrl_c, &mut serve);
    assert!(app.input.is_empty(), "first ctrl+c clears the text");
    assert!(
        !serve.sent.iter().any(|m| m.contains("interrupt")),
        "no interrupt while text was present"
    );
    app.key(ctrl_c, &mut serve);
    assert!(
        serve.sent.iter().any(|m| m.contains("interrupt")),
        "second ctrl+c interrupts the turn"
    );
}

#[test]
fn up_down_in_the_input_walk_history_and_restore_the_draft() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    for t in ["first", "second", "third"] {
        app.input = t.chars().collect();
        app.send_prompt(&mut serve);
    }
    assert_eq!(app.prompt_history, vec!["first", "second", "third"]);
    // type an unsent draft, then walk back through history
    app.input = "ABC".chars().collect();
    app.cursor = 3;
    let text = |app: &App| app.input.iter().collect::<String>();
    let up = |app: &mut App| app.history_up();
    let down = |app: &mut App| app.history_down();
    assert!(up(&mut app) && up(&mut app) && up(&mut app));
    assert_eq!(app.history_nav, Some(0));
    assert_eq!(text(&app), "first");
    assert!(up(&mut app), "stays at the oldest");
    assert_eq!(app.history_nav, Some(0));
    assert!(down(&mut app));
    assert_eq!(text(&app), "second");
    // down past the newest entry lands back on the unsent draft
    assert!(down(&mut app) && down(&mut app));
    assert_eq!(app.history_nav, None);
    assert_eq!(text(&app), "ABC");
    assert_eq!(app.cursor, 3);
    // the user's exact story: recall XYZ over draft ABC, edit, send
    app.prompt_history.push("XYZ".into());
    app.input = "ABC".chars().collect();
    app.cursor = 3;
    assert!(up(&mut app));
    assert_eq!(text(&app), "XYZ");
    for c in "O".chars() {
        app.insert_char(c);
    }
    app.send_prompt(&mut serve);
    assert_eq!(app.prompt_history.last().map(String::as_str), Some("XYZO"));
    assert_eq!(text(&app), "ABC", "the draft comes back after sending");
    assert_eq!(app.history_nav, None, "navigation ended by the send");
    // esc while browsing (turn done, so esc is not interrupt): draft back
    app.busy = false;
    app.input = "keep".chars().collect();
    app.cursor = 4;
    assert!(up(&mut app));
    assert_eq!(text(&app), "XYZO");
    app.key(KeyCode::Esc.into(), &mut serve);
    assert_eq!(text(&app), "keep");
}

#[test]
fn sent_slash_commands_join_the_history_but_noise_does_not() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // a real command: recorded, with arguments kept as typed
    app.input = "/model gpt-5".chars().collect();
    app.key(KeyCode::Enter.into(), &mut serve);
    // the same command again: deduped against the last entry
    app.input = "/model gpt-5".chars().collect();
    app.key(KeyCode::Enter.into(), &mut serve);
    // usage error: bare /model only prints the usage line, nothing changes
    app.input = "/model".chars().collect();
    app.key(KeyCode::Enter.into(), &mut serve);
    // exits and context resets: never recalled
    for cmd in ["/help", "/clear"] {
        app.input = cmd.chars().collect();
        app.key(KeyCode::Enter.into(), &mut serve);
    }
    assert_eq!(app.prompt_history, vec!["/model gpt-5"]);
    // …and ↑ recalls it into the box like any prompt
    let up = |app: &mut App| app.history_up();
    assert!(up(&mut app));
    assert_eq!(app.input.iter().collect::<String>(), "/model gpt-5");
}

#[test]
fn up_down_in_a_multiline_input_move_the_cursor_until_the_edge() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.prompt_history.push("old".into());
    app.input = "one\ntwo\nthree".chars().collect();
    app.cursor = app.input.len(); // end of line 3
    assert!(app.history_up());
    assert_eq!(app.cursor_line(), (1, 3), "climbed to line 2");
    assert_eq!(app.history_nav, None, "not history yet");
    assert!(app.history_up());
    assert_eq!(app.cursor_line(), (0, 3));
    assert!(app.history_up(), "now it recalls history");
    assert!(app.history_nav.is_some());
    assert!(app.history_down());
    assert_eq!(
        app.cursor_line(),
        (0, 3),
        "down enters the recalled text first"
    );
    // empty history + empty input: the key is not consumed
    let mut fresh = App::new();
    assert!(!fresh.history_up());
    assert!(!fresh.history_down());
}

#[test]
fn thinking_lines_get_a_two_column_gutter_and_wrap_narrower() {
    let texts = vec![
        "普通一行".to_string(),
        format!("{THINK_ICON} 思考内容比较长需要折行思考内容比较长需要折行"),
    ];
    let flags = vec![false, true];
    let rows = wrap_chat_rows_flagged(&texts, 12, &flags);
    assert!(!rows[0].think);
    assert!(
        rows.iter().skip(1).all(|r| r.think),
        "all rows of the thinking line"
    );
    assert!(
        rows.iter().skip(1).all(|r| display_width(&r.text) <= 10),
        "wraps at 12-2 for the gutter: {:?}",
        rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>()
    );
    // click mapping skips the "▍ " gutter
    let mut app = App::new();
    app.chat_rows = vec![ChatRow {
        line: 0,
        cs: 0,
        ce: 4,
        text: "汉字汉字".into(),
        x: 0,
        user: false,
        think: true,
        border: false,
        wordmark: false,
        panel: None,
        panel_button: false,
    }];
    assert_eq!(
        app.chat_line_hit(0, 1, 0).map(|(_, _, i)| i),
        Some(0),
        "gutter clamps to 0"
    );
    assert_eq!(
        app.chat_line_hit(0, 2, 0).map(|(_, _, i)| i),
        Some(0),
        "text starts at col 2"
    );
    assert_eq!(
        app.chat_line_hit(0, 4, 0).map(|(_, _, i)| i),
        Some(1),
        "汉 spans 2-3"
    );
}

#[test]
fn long_bash_commands_show_a_one_line_brief_and_interrupts_are_warnings() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let long = format!("for p in a b; do\n  curl {}\ndone", "x".repeat(300));
    app.handle(
            Event::Server(
                0,
                serde_json::json!({"type":"tool_result","call":{"id":"t9","name":"bash","input":{"command":long}},"ms":7,"isError":true,"output":"/a\n[interrupted]"}).into(),
            ),
            &mut serve,
        );
    let line = app.lines.last().unwrap();
    assert_eq!(
        line.text,
        "⚙ bash for p in a b; do…（共 3 行） · 7ms · 已中断"
    );
    assert!(line.tone == Tone::Warning, "an interrupt is not an error");
    assert_eq!(line.call.as_deref(), Some(long.as_str()));
    // the viewer shows the whole command above the output
    let text = App::line_viewer_text(line).unwrap();
    assert!(text.starts_with("$ for p in a b; do\n  curl xxx"), "{text}");
    assert!(text.ends_with("/a\n[interrupted]"), "{text}");
    // drawn, the line is refitted to the chat width: always exactly one row
    for w in [40u16, 60, 100, 150] {
        let mut t = Terminal::new(TestBackend::new(w, 12)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let shown = app.chat_lines().last().unwrap().text.clone();
        assert!(display_width(&shown) <= w as usize, "{w}: {shown}");
        assert!(
            shown.ends_with("…（共 3 行） · 7ms · 已中断"),
            "{w}: {shown}"
        );
        assert_eq!(
            app.chat_rows
                .iter()
                .filter(|r| r.text.starts_with("⚙"))
                .count(),
            1
        );
    }
    let long_one = format!("echo {}", "y".repeat(300));
    app.handle(
            Event::Server(
                0,
                serde_json::json!({"type":"tool_result","call":{"id":"t8","name":"bash","input":{"command":long_one}},"ms":3,"isError":false,"output":"y"}).into(),
            ),
            &mut serve,
        );
    let mut t = Terminal::new(TestBackend::new(80, 12)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let shown = app.chat_lines().last().unwrap().text.clone();
    assert!(
        display_width(&shown) <= 80 && shown.ends_with("y… · 3ms"),
        "{shown}"
    );
    // fit_call: short calls stay whole, CJK counts 2 columns
    assert_eq!(fit_call("ls", 10), "ls");
    assert_eq!(fit_call("一二三四五六七八九十", 12), "一二三四五…");
    // a real failure stays red; old sessions' [exit null] reads as interrupted
    assert!(!App::interrupted_output(Some("boom\n[exit 1]")));
    assert!(App::interrupted_output(Some("[exit null]")));
    // the transcript keeps the full command
    app.open_transcript();
    let t = &app.viewer.as_ref().unwrap().text;
    assert!(t.contains("  $   curl xxx"), "{t}");
}

#[test]
fn a_running_call_shows_its_command_as_the_arguments_arrive() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    let ev = |v: Value| Event::Server(0, v.into());
    app.handle(
        ev(json!({"type":"stream","event":{"type":"tool_call_start","id":"t1","name":"bash"}})),
        &mut serve,
    );
    assert_eq!(
        app.lines.last().unwrap().text,
        "⚙ bash …",
        "nothing to show yet"
    );
    // the arguments stream in pieces: a partial JSON is kept whole for the viewer only
    app.handle(ev(json!({"type":"stream","event":{"type":"tool_call_delta","id":"t1","delta":"{\"command\": \"npm test && sleep"}})), &mut serve);
    assert_eq!(
        app.lines.last().unwrap().text,
        "⚙ bash …",
        "not parseable yet: the brief waits"
    );
    assert_eq!(
        App::line_viewer_text(app.lines.last().unwrap()).as_deref(),
        Some("$ {\"command\": \"npm test && sleep")
    );
    // complete: the row reads as the command, long before any result exists
    app.handle(ev(json!({"type":"stream","event":{"type":"tool_call_delta","id":"t1","delta":" 900\", \"timeout\": 1200}"}})), &mut serve);
    assert_eq!(
        app.lines.last().unwrap().text,
        "⚙ bash npm test && sleep 900"
    );
    assert!(app.running_tools.contains("t1"), "still running");
    assert_eq!(
        App::line_viewer_text(app.lines.last().unwrap()).as_deref(),
        Some("$ npm test && sleep 900")
    );
    // drawn on a narrow terminal the brief is fitted, one row
    let mut t = Terminal::new(TestBackend::new(30, 8)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let shown = app.chat_lines().last().unwrap().text.clone();
    assert!(display_width(&shown) <= 30, "{shown}");
    // the result freezes the same line, with the whole command kept
    app.handle(ev(json!({"type":"tool_result","call":{"id":"t1","name":"bash","input":{"command":"npm test && sleep 900","timeout":1200}},"ms":9,"output":"ok"})), &mut serve);
    let line = app.lines.last().unwrap();
    assert_eq!(line.text, "⚙ bash npm test && sleep 900 · 9ms");
    assert_eq!(line.call.as_deref(), Some("npm test && sleep 900"));
    assert!(app.tool_args.is_empty(), "retired with the call");
}

#[test]
fn running_gear_cycles_color_and_settles_when_the_tool_finishes() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.handle(
            Event::Server(
                0,
                serde_json::json!({"type":"stream","event":{"type":"tool_call_start","id":"t1","name":"bash"}}).into(),
            ),
            &mut serve,
        );
    assert_eq!(app.lines.last().unwrap().text, "⚙ bash …");
    assert!(app.running_tools.contains("t1"));
    {
        let mut t = Terminal::new(TestBackend::new(30, 8)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let b = t.backend().buffer();
        // frame is frozen at 0 under test: the wave's bright first step,
        // in 24-bit or the 256-color cube
        let fg = b[(0, 0)].fg;
        assert!(
            matches!(fg, Color::Indexed(123) | Color::Rgb(120, 225, 240)),
            "running gear is lit: {fg:?}"
        );
    }
    app.handle(
            Event::Server(
                0,
                serde_json::json!({"type":"tool_result","call":{"id":"t1","name":"bash","input":{"command":"ls"}},"ms":5,"isError":false,"output":"x"}).into(),
            ),
            &mut serve,
        );
    assert!(app.running_tools.is_empty(), "the result retires the id");
    // the running line froze INTO the summary: one ⚙ line, not two
    let gears: Vec<&str> = app
        .lines
        .iter()
        .filter(|l| l.text.starts_with("⚙"))
        .map(|l| l.text.as_str())
        .collect();
    assert_eq!(gears, vec!["⚙ bash ls · 5ms"], "{gears:?}");
    assert_eq!(app.lines.last().unwrap().output.as_deref(), Some("x"));
    assert_eq!(app.lines.last().unwrap().tool_id, None);
    {
        let mut t = Terminal::new(TestBackend::new(30, 8)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let b = t.backend().buffer();
        let gear_row = app
            .chat_rows
            .iter()
            .position(|r| r.text.starts_with("⚙"))
            .unwrap();
        assert_eq!(
            b[(0, gear_row as u16)].fg,
            Color::DarkGray,
            "finished gears settle back to the muted tone"
        );
    }
    // and the pure cycle steps through the wave as frames advance
    assert_eq!(gear_color(0, true), gear_color(8, true), "period 8 frames");
    assert_ne!(gear_color(0, true), gear_color(2, true), "color moves");
    assert_eq!(gear_color(7, false), Color::DarkGray, "idle is flat");
}

#[test]
fn thinking_bar_wave_flows_down_and_freezes_when_idle() {
    // not animating: flat dim
    assert_eq!(thinking_bar_color(0, 0, false), Color::DarkGray);
    assert_eq!(thinking_bar_color(99, 5, false), Color::DarkGray);
    // animating: the wave flows downward — a row's color now reappears one row
    // below on the next frame
    for f in 0..16u128 {
        for r in 0..7usize {
            assert_eq!(
                thinking_bar_color(f, r, true),
                thinking_bar_color(f.wrapping_add(1), r + 1, true),
                "frame {f} row {r}"
            );
        }
    }
    // the wave is periodic in rows and covers the bright head
    let wave: Vec<Color> = (0..8).map(|r| thinking_bar_color(0, r, true)).collect();
    assert_eq!(wave[0], think_wave()[0]);
    assert!(
        wave.contains(&think_wave()[4]),
        "the bright head is in the wave"
    );
    // both palettes share the shape: dim ends, one bright peak, mirrored
    for w in [&THINK_WAVE, &THINK_WAVE_256] {
        assert_eq!(w[3], w[5]);
        assert_eq!(w[1], w[7]);
        assert_ne!(w[4], w[3]);
    }
    assert_eq!(
        thinking_bar_color(8, 0, true),
        thinking_bar_color(0, 0, true)
    );
}

#[test]
fn long_thinking_is_kept_whole_and_collapses_with_an_expand_hint() {
    let mut app = App::new();
    let body: String = (0..10)
        .map(|i| format!("第{i}步推理"))
        .collect::<Vec<_>>()
        .join("\n");
    app.thinking = body.clone();
    app.commit_stream();
    let line = app.lines.last().unwrap();
    assert_eq!(
        line.text,
        format!("{THINK_ICON} {body}"),
        "no 400-char truncation"
    );
    let shown = app.chat_lines().last().unwrap().text.clone();
    assert_eq!(
        shown.lines().count(),
        3,
        "3 preview lines, the hint rides after the …: {shown}"
    );
    assert!(
        shown
            .lines()
            .last()
            .unwrap()
            .ends_with("… 双击展开思考（还有 42 字 · 共 10 行）"),
        "{shown}"
    );
    // a second long block: only the count, glued to the …
    app.thinking = body.clone();
    app.commit_stream();
    let second = app.chat_lines().last().unwrap().text.clone();
    assert!(
        !second.contains("双击"),
        "taught once, not on every block: {second}"
    );
    assert!(second.ends_with("…（还有 42 字 · 共 10 行）"), "{second}");
    app.lines.pop();
    assert!(!shown.contains("第9步推理"));
    app.lines.last_mut().unwrap().expanded = true; // what a double-click does
    let shown = app.chat_lines().last().unwrap().text.clone();
    assert!(
        shown.contains("第9步推理") && shown.contains("双击收起思考"),
        "{shown}"
    );
    app.lines.last_mut().unwrap().expanded = false;
    assert!(!app.chat_lines().last().unwrap().text.contains("第9步推理"));
}

#[test]
fn short_thinking_shows_in_full_without_a_hint() {
    let mut app = App::new();
    app.thinking = "想一下".into();
    app.commit_stream();
    assert_eq!(
        app.chat_lines().last().unwrap().text,
        format!("{THINK_ICON} 想一下")
    );
    assert_eq!(display_width(THINK_ICON), 2, "one emoji, two cells");
    app.ascii = true;
    assert_eq!(app.chat_lines().last().unwrap().text, "* 想一下");
}

#[test]
fn copy_button_under_a_finished_reply_copies_that_reply() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "hello **world**\nsecond line".into();
    app.commit_stream();
    assert_eq!(
        app.lines.last().map(|l| l.text.as_str()),
        Some("[Copy]"),
        "the button sits under the finished reply"
    );
    assert_eq!(
        app.lines.last().and_then(|l| l.copy_text.as_deref()),
        Some("hello **world**\nsecond line"),
        "the button copies the original reply, markdown included"
    );
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let g = app
        .chat_rows
        .iter()
        .position(|r| r.text.contains("[Copy]"))
        .expect("Copy is drawn");
    let y = g as u16 - app.chat_scroll_offset as u16 + app.chat_area.y;
    let x = app.chat_area.x + 1;
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        x,
        y,
    );
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Up(MouseButton::Left),
        x,
        y,
    );
    assert!(
        app.toast.as_ref().is_some_and(|(t, _)| {
            t.contains("已复制助手回复") || t.contains("Copied the assistant reply")
        }),
        "click confirms the copy: {:?}",
        app.toast
    );
    // reasoning alone is not a reply: no button
    let mut thinking = App::new();
    thinking.thinking = "hmm".into();
    thinking.commit_stream();
    assert!(
        thinking.lines.iter().all(|l| l.copy_text.is_none()),
        "thinking-only commits get no Copy button"
    );
}

#[test]
fn clipboard_command_sets_and_persists_the_copy_path() {
    use crate::clipboard::{Mode, mode, set_mode};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/clipboard osc52", &mut serve);
    assert_eq!(mode(), Mode::Osc52);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["clipboard"].as_str()),
        (Some("set_clipboard"), Some("osc52"))
    );
    app.run_slash("/clipboard bogus", &mut serve);
    assert_eq!(mode(), Mode::Osc52, "bad arg changes nothing");
    assert_eq!(serve.sent.len(), 1);
    app.run_slash("/clipboard", &mut serve);
    assert!(app.lines.last().unwrap().text.contains("剪贴板：osc52"));
    set_mode(Mode::Auto);
}

#[test]
fn ascii_mode_plainifies_emoji() {
    assert_eq!(
        asciify("❓ 选 · ➕ 并入 · 📋 排队 · ≡ 排队 · ▣ 图片 · 📂 目录 · 🎉✅"),
        "? 选 · + 并入 · # 排队 · # 排队 · @ 图片 · > 目录 · *v"
    );
    assert_eq!(
        asciify("中文 ⚙ ❯ ▍"),
        "中文 ⚙ ❯ ▍",
        "non-emoji symbols stay"
    );
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/ascii", &mut serve);
    assert!(app.ascii);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["ascii"].as_bool()),
        (Some("set_ascii"), Some(true))
    );
    app.push("➕ 已并入", Tone::Success);
    assert_eq!(app.chat_lines().last().unwrap().text, "+ 已并入");
    app.run_slash("/ascii off", &mut serve);
    assert!(!app.ascii);
    app.run_slash("/ascii maybe", &mut serve);
    assert!(!app.ascii, "bad arg changes nothing");
}

#[test]
fn thinking_rows_render_with_the_bar_and_the_text_indented() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push(format!("{THINK_ICON} 这是思考"), Tone::Thinking);
    app.busy = true;
    let mut t = Terminal::new(TestBackend::new(30, 10)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let b = t.backend().buffer();
    let row: String = (0..30).map(|x| b[(x, 0)].symbol().to_string()).collect();
    // wide chars leave blank continuation cells — compare with spaces removed
    let tight = row.replace(' ', "");
    assert!(tight.starts_with("▍🤖"), "{row:?}");
    assert!(tight.contains("这是思考"), "{row:?}");
    assert_eq!(b[(1, 0)].symbol(), " ", "one space gutter pad");
    assert!(app.chat_rows.iter().all(|r| r.think));
    // the icon is upright, the reasoning italic
    let icon_x = (0..30).find(|&x| b[(x, 0)].symbol() == THINK_ICON).unwrap();
    assert!(
        !b[(icon_x, 0)].modifier.contains(Modifier::ITALIC),
        "🤖 not italic"
    );
    let text_x = (0..30).find(|&x| b[(x, 0)].symbol() == "这").unwrap();
    assert!(
        b[(text_x, 0)].modifier.contains(Modifier::ITALIC),
        "reasoning stays italic"
    );
}

#[test]
fn status_session_id_click_copies_to_clipboard() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.session_full = "a1b2c3d4e5f67890".into();
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let area = app.session_id_area;
    assert!(area.width > 0, "the sess span is a click target");
    assert_eq!(area.y, 23, "on the status row");
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(MouseButton::Left),
            column: area.x + 2,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("已复制会话 id") && t.contains("a1b2c3d4e5f67890")),
        "click confirms the copy"
    );
}

#[test]
fn clicking_the_model_in_the_footer_opens_the_model_picker_on_the_current_model() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.mode = "auto".into();
    app.model = "apikeyfan/claude-opus-5-5".into();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let area = app.model_area;
    let b = terminal.backend().buffer();
    let under: String = (area.x..area.x + area.width)
        .map(|x| b[(x, area.y)].symbol())
        .collect();
    assert_eq!(
        under, "claude-opus-5-5 apikeyfan",
        "the target covers exactly the model"
    );
    let click = |app: &mut App, serve: &mut Serve, x: u16| {
        app.handle(
            Event::Mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(MouseButton::Left),
                column: x,
                row: area.y,
                modifiers: KeyModifiers::NONE,
            }),
            serve,
        );
    };
    let click_at = |app: &mut App, serve: &mut Serve, x: u16, y: u16| {
        app.handle(
            Event::Mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(MouseButton::Left),
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            }),
            serve,
        );
    };
    // the mode label beside it opens the mode picker instead, on the current mode
    let mode = app.mode_area;
    assert_eq!(
        (mode.x, mode.y, mode.width),
        (area.x - 7, area.y, 4),
        "covers `auto` on the footer"
    );
    click(&mut app, &mut serve, mode.x + 1);
    assert!(serve.sent.iter().all(|s| !s.contains("\"models\"")));
    let p = app.picker.take().expect("mode picker opens");
    assert!(p.kind == PickerKind::Mode);
    assert_eq!(p.items[p.sel].id, "auto", "current mode is selected");
    // the " · " between them is neither
    click(&mut app, &mut serve, mode.x + mode.width + 1);
    assert!(app.picker.is_none() && serve.sent.is_empty());
    click(&mut app, &mut serve, area.x + 3);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "models");
    app.frame(
            json!({"type":"result","id":sent["id"],"ok":true,"data":{"current":"apikeyfan/claude-opus-5-5","models":[
                {"id":"zhipu-plan/glm-5.4","platform":"zhipu","keyed":true},
                {"id":"apikeyfan/claude-opus-5-5","platform":"apikeyfan","keyed":true}
            ]}}),
            &mut serve,
        );
    let p = app.picker.as_ref().expect("model picker opens");
    assert!(p.kind == PickerKind::Model);
    assert_eq!(
        p.items[p.sel].id, "apikeyfan/claude-opus-5-5",
        "current model is selected"
    );
    // a second click on the model closes it again
    terminal.draw(|f| app.draw(f)).unwrap();
    click(&mut app, &mut serve, area.x + 3);
    assert!(app.picker.is_none(), "second click closes the model picker");
    // clicking the mode while the model picker is open swaps to the mode picker
    app.run_slash("/model", &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    let models = json!({"type":"result","id":sent["id"],"ok":true,"data":{"current":"apikeyfan/claude-opus-5-5","models":[
        {"id":"zhipu-plan/glm-5.4","platform":"zhipu","keyed":true},
        {"id":"apikeyfan/claude-opus-5-5","platform":"apikeyfan","keyed":true}
    ]}});
    app.frame(models.clone(), &mut serve);
    terminal.draw(|f| app.draw(f)).unwrap();
    click(&mut app, &mut serve, mode.x + 1);
    assert!(
        app.picker
            .as_ref()
            .is_some_and(|p| p.kind == PickerKind::Mode),
        "mode replaces model"
    );
    terminal.draw(|f| app.draw(f)).unwrap();
    click(&mut app, &mut serve, mode.x + 1);
    assert!(app.picker.is_none(), "second click closes the mode picker");
    // …and the other way round
    click(&mut app, &mut serve, mode.x + 1);
    terminal.draw(|f| app.draw(f)).unwrap();
    let n = serve.sent.len();
    click(&mut app, &mut serve, area.x + 3);
    assert!(
        app.picker.is_none() && serve.sent.len() == n + 1,
        "model click asks for the model list"
    );
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "models");
    let mut models = models;
    models["id"] = sent["id"].clone();
    app.frame(models, &mut serve);
    // a click on a model row in the picker picks it
    terminal.draw(|f| app.draw(f)).unwrap();
    let b = terminal.backend().buffer();
    let pop = app.picker_area;
    let row = (pop.y..pop.y + pop.height)
        .find(|&y| {
            (pop.x..pop.x + pop.width)
                .map(|x| b[(x, y)].symbol())
                .collect::<String>()
                .contains("glm-5.4")
        })
        .expect("glm-5.4 row drawn");
    click_at(&mut app, &mut serve, pop.x + 6, row);
    assert!(app.picker.is_none(), "picking closes the picker");
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "set_model");
    assert_eq!(sent["modelId"], "zhipu-plan/glm-5.4");
}
