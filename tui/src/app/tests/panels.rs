use super::*;

#[test]
fn diagnostics_frames_feed_the_problems_list_and_the_status_badge() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    assert!(
        app.status_segments_text().find('✗').is_none(),
        "no badge before any diagnostics"
    );
    app.frame(diag_frame("src/b.ts", 4, "warning", "unused x"), &mut serve);
    app.frame(diag_frame("src/a.ts", 12, "error", "bad type"), &mut serve);
    // the newest list for a file replaces its older one
    app.frame(diag_frame("src/a.ts", 2, "error", "another"), &mut serve);
    let status = app.status_segments_text();
    assert!(status.contains(" ✗1 ⚠1 /problems "), "{status}");

    app.run_slash("/problems", &mut serve);
    assert!(app.problems_manage);
    let rows: Vec<String> = app.problem_rows().into_iter().map(|(t, _)| t).collect();
    assert_eq!(rows.len(), 2, "files by name");
    assert!(
        rows[0].starts_with("src/a.ts:2:3  ✗ another"),
        "{}",
        rows[0]
    );
    assert!(
        rows[1].starts_with("src/b.ts:4:3  ⚠ unused x"),
        "{}",
        rows[1]
    );

    // an empty list drops its file; with the last one gone, so is the badge
    app.frame(
        json!({"type": "diagnostics", "file": "src/a.ts", "problems": []}),
        &mut serve,
    );
    assert_eq!(app.problem_count(), 1);
    app.frame(
        json!({"type": "diagnostics", "file": "src/b.ts", "problems": []}),
        &mut serve,
    );
    assert!(app.problems.is_empty());
    assert!(!app.status_segments_text().contains('✗'));
}

#[test]
fn problems_manage_enter_fills_a_fix_request_and_esc_only_closes() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(diag_frame("src/a.ts", 12, "error", "bad type"), &mut serve);
    app.frame(diag_frame("src/b.ts", 3, "error", "second"), &mut serve);
    app.run_slash("/problems", &mut serve);
    let key = |app: &mut App, serve: &mut Serve, c: KeyCode| app.key(c.into(), serve);
    key(&mut app, &mut serve, KeyCode::Down);
    key(&mut app, &mut serve, KeyCode::Enter);
    assert!(!app.problems_manage);
    let draft: String = app.input.iter().collect();
    assert_eq!(draft, "请修复 @src/b.ts#3：second");
    // Esc closes without touching the draft; a closed list ignores its keys
    app.run_slash("/problems", &mut serve);
    key(&mut app, &mut serve, KeyCode::Esc);
    assert!(!app.problems_manage);
    key(&mut app, &mut serve, KeyCode::Char('x'));
    assert_eq!(
        app.problem_count(),
        2,
        "x only clears while the list is open"
    );
    app.run_slash("/problems", &mut serve);
    key(&mut app, &mut serve, KeyCode::Char('x'));
    assert_eq!(app.problem_count(), 0, "x clears the list while it is open");
    assert!(!app.status_segments_text().contains('✗'));
    assert!(serve.sent.is_empty(), "nothing was sent to serve");
}

#[test]
fn a_narrow_status_bar_keeps_the_error_count_of_the_problems_badge() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(diag_frame("src/a.ts", 12, "error", "bad type"), &mut serve);
    app.frame(diag_frame("src/b.ts", 3, "warning", "unused"), &mut serve);
    // 20 columns cannot hold " ✗1 ⚠1 /problems ": the badge keeps its error count only
    let narrow = app.status_segments_text_at(20);
    assert!(narrow.contains(" ✗1 "), "{narrow}");
    assert!(!narrow.contains("/problems"), "{narrow}");
    assert!(!narrow.contains('⚠'), "{narrow}");
    assert_eq!(
        app.status_segments_text_at(40)
            .contains(" ✗1 ⚠1 /problems "),
        true
    );
}

#[test]
fn problems_badge_click_opens_the_list() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(diag_frame("src/a.ts", 12, "error", "bad type"), &mut serve);
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let area = app.problems_area;
    assert!(area.width > 0, "the badge is on the status bar");
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        area.x + 1,
        area.y,
    );
    assert!(app.problems_manage);
    // the manager is the top of the input box: no scrim, its own rule, its rows between
    // the box's spines, each with a [填入] button
    term.draw(|f| app.draw(f)).unwrap();
    assert!(app.modal_rect.is_none(), "nothing is dimmed any more");
    let top = app.manage_area;
    assert!(top.height >= 3, "the manager holds its rows: {top:?}");
    assert_eq!(
        top.y + top.height,
        app.input_area.y,
        "it is the top of the input box"
    );
    let rule: String = (0..100u16)
        .map(|x| term.backend().buffer()[(x, top.y)].symbol().to_string())
        .collect::<String>()
        .replace(' ', "");
    assert!(rule.contains("诊断(1)"), "the title counts them: {rule}");
    assert!(rule.contains("enter填入"), "the keys ride the rule: {rule}");
    assert_eq!(
        app.problems_fill_buttons.len(),
        1,
        "one [填入] per diagnostic"
    );
    let screen = term.backend().to_string();
    assert!(
        screen.contains("src/a.ts:12:3"),
        "the row names file, line and column"
    );
    assert!(screen.contains("bad type"), "and the server's message");
    // the rule's key hint is itself clickable (the same contract as the other managers)
    let hint_hits = app
        .hint_buttons
        .iter()
        .filter(|(r, _)| r.y == top.y)
        .count();
    assert!(
        hint_hits >= 3,
        "the keys on the rule can be clicked: {hint_hits}"
    );
    assert_eq!(app.problems_rows.len(), 1);
    let (row_rect, row) = app.problems_rows[0];
    assert_eq!(row, 0);
    // the wheel moves the selection instead of scrolling the chat
    let before = app.scroll_back;
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::ScrollDown,
        row_rect.x + 2,
        row_rect.y,
    );
    assert_eq!(app.problems_sel, 0, "one row: the selection cannot move");
    assert_eq!(app.scroll_back, before, "the chat behind did not scroll");
}

#[test]
fn retry_frames_show_attempt_progress() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
            json!({"type": "retry", "attempt": 1, "max": 3, "reason": "connection reset [ECONNRESET]",
                "delayMs": 1000, "text": "⟳ 请求失败（connection reset [ECONNRESET]），1 秒后第 1/3 次重试…"}),
            &mut serve,
        );
    app.frame(
        json!({"type": "retry", "attempt": 2, "max": 3, "reason": "HTTP 503"}),
        &mut serve,
    );
    // one line, the newest attempt: the previous one is replaced, not stacked
    let retries: Vec<&str> = app
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .filter(|t| t.starts_with("⟳ "))
        .collect();
    assert_eq!(retries, ["⟳ retry 2/3: HTTP 503"]);
    assert_eq!(app.lines.len(), 1, "the first attempt's line is gone");
}

#[test]
fn a_stalled_stream_retry_replaces_the_timeout_line_too() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // the exact line serve builds for a stream that goes quiet (transport.rs): a timeout
    // is a retry like any other, so a run of them is one line, the newest attempt
    let reason = "stream stalled: no data for 180s";
    for attempt in 1..=3u64 {
        let text = tango_core::modelutil::retry_text(attempt, 10, reason, 1000.0);
        app.frame(
            json!({"type": "retry", "attempt": attempt, "max": 10, "reason": reason,
                    "delayMs": 1000, "text": text}),
            &mut serve,
        );
    }
    let retries: Vec<&str> = app
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .filter(|t| t.starts_with("⟳ "))
        .collect();
    assert_eq!(retries.len(), 1, "{retries:?}");
    assert!(retries[0].contains("第 3/10 次重试"), "{}", retries[0]);
    assert!(retries[0].contains(reason), "{}", retries[0]);
}

/// The hubs behind tknet.ai answer a transient failure *after* the first token. The transport
/// throws that partial away and asks again; the screen has to do the same, or the retry's
/// answer lands under a half an answer that was never real.
#[test]
fn a_reset_frame_discards_the_partial_and_its_unfinished_tool_rows() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.frame(
        json!({"type":"stream","event":{"type":"text","delta":"half an"}}),
        &mut serve,
    );
    app.frame(
        json!({"type":"stream","event":{"type":"thinking","delta":"some thinking"}}),
        &mut serve,
    );
    app.frame(
        json!({"type":"stream","event":{"type":"tool_call_start","id":"t1","name":"bash"}}),
        &mut serve,
    );
    app.frame(
            json!({"type":"stream","event":{"type":"tool_call_delta","id":"t1","delta":"{\"command\":\"ls\"}"}}),
            &mut serve,
        );
    // one call did finish: its row is history and stays
    app.frame(
            json!({"type":"tool_result","call":{"id":"t1","name":"bash","input":{"command":"ls"}},"ms":5,"output":"ok"}),
            &mut serve,
        );
    app.frame(
        json!({"type":"stream","event":{"type":"tool_call_start","id":"t2","name":"read"}}),
        &mut serve,
    );
    app.frame(
            json!({"type":"stream","event":{"type":"reset","reason":"api_error: The model service is temporarily unavailable"}}),
            &mut serve,
        );
    assert!(app.stream.is_empty(), "{:?}", app.stream);
    assert!(app.thinking.is_empty(), "{:?}", app.thinking);
    assert_eq!(
        app.turn_chars, 0,
        "the discarded partial is no longer counted"
    );
    assert!(app.tool_args.is_empty() && app.running_tools.is_empty());
    let gears: Vec<&str> = app
        .lines
        .iter()
        .filter(|l| l.text.starts_with("⚙"))
        .map(|l| l.text.as_str())
        .collect();
    assert_eq!(gears, vec!["⚙ bash ls · 5ms"], "{gears:?}");
    assert!(
        app.lines.iter().all(|l| l.tool_id.is_none()),
        "nothing keeps spinning"
    );
    let last = app.lines.last().unwrap();
    assert!(last.text.starts_with("⟳ "), "{:?}", last.text);
    assert_eq!(last.tone, Tone::Muted);
    // and the retry line that follows takes that note's place instead of stacking
    app.frame(
            json!({"type":"retry","attempt":1,"max":3,"reason":"api_error","text":"⟳ retry 1/3: api_error"}),
            &mut serve,
        );
    let notes: Vec<&str> = app
        .lines
        .iter()
        .filter(|l| l.text.starts_with("⟳ "))
        .map(|l| l.text.as_str())
        .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
}

/// A turn that dies after its first token leaves the partial on screen and nothing committed.
/// The next prompt must not write its answer onto the end of it.
#[test]
fn a_new_prompt_after_a_started_error_does_not_append_to_the_old_partial() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.frame(
        json!({"type":"stream","event":{"type":"text","delta":"the old"}}),
        &mut serve,
    );
    app.frame(
        json!({"type":"error","message":"the model service is temporarily unavailable"}),
        &mut serve,
    );
    app.busy = false;
    app.submit_prompt_display(&mut serve, "and now?".into(), None, vec![]);
    assert!(
        app.stream.is_empty() && app.thinking.is_empty(),
        "the failed turn's partial is gone with the turn: {:?}",
        app.stream
    );
    app.frame(
        json!({"type":"stream","event":{"type":"text","delta":"fresh answer"}}),
        &mut serve,
    );
    app.frame(json!({"type":"message"}), &mut serve);
    let texts: Vec<&str> = app.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(texts.contains(&"fresh answer"), "{texts:?}");
    assert!(
        !texts.iter().any(|t| t.contains("the old")),
        "the discarded partial never merges in: {texts:?}"
    );
}

#[test]
fn a_retry_after_output_keeps_the_earlier_retry_line() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type": "retry", "attempt": 1, "max": 3, "reason": "HTTP 503"}),
        &mut serve,
    );
    // the request got through and streamed text before failing again: that text is
    // conversation, so the retry above it is history, not a line to overwrite
    app.push("partial answer", Tone::Text);
    app.frame(
        json!({"type": "retry", "attempt": 2, "max": 3, "reason": "HTTP 503"}),
        &mut serve,
    );
    let retries: Vec<&str> = app
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .filter(|t| t.starts_with("⟳ "))
        .collect();
    assert_eq!(retries, ["⟳ retry 1/3: HTTP 503", "⟳ retry 2/3: HTTP 503"]);
}

#[test]
fn a_modal_dialog_dims_the_rest_of_the_screen_in_both_themes() {
    use crate::dialog::DialogPalette;
    use ratatui::{Terminal, backend::TestBackend};
    for theme in [Theme::dark(), Theme::light()] {
        let mut app = App::new();
        app.theme = theme;
        app.permission = Some(Permission {
            request: 1,
            name: "bash".into(),
            detail: "git push origin main".into(),
            reason: "publishes to a remote".into(),
            brief: String::new(),
            rules: Vec::new(),
        });
        // every prompt — permission, pickers, the /todo, /queue and /problems managers,
        // even the /problems context menu — now works inside the box or floats without a
        // scrim; only the transcript reader still covers the screen and dims it
        app.push_user("第一问");
        app.push("回答", Tone::Text);
        app.open_transcript();
        assert!(app.viewer.is_some(), "the transcript opened");
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let keep = app.modal_rect.expect("the reader is modal");
        let p = DialogPalette::for_theme(theme);
        let b = term.backend().buffer();
        let mut undimmed = 0;
        let mut surface = 0;
        for y in 0..30u16 {
            for x in 0..100u16 {
                let bg = b[(x, y)].bg;
                if keep.contains(Position::new(x, y)) {
                    if bg == p.surface {
                        surface += 1;
                    }
                } else if bg != p.scrim {
                    // the right half of a wide glyph (the 🕘 in the status bar) keeps
                    // the style of its left cell: the terminal paints both, and the
                    // frame diff never sends the blank cell after a wide symbol
                    let half_of_wide = x > 0 && display_width(b[(x - 1, y)].symbol()) == 2;
                    if !half_of_wide {
                        undimmed += 1;
                    }
                }
            }
        }
        assert_eq!(undimmed, 0, "every cell outside the dialog is on the scrim");
        assert!(surface > 0, "the dialog keeps its own surface");
    }
}

#[test]
fn nothing_is_dimmed_without_a_modal_and_not_behind_the_completion_popup() {
    use crate::dialog::DialogPalette;
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let scrim = DialogPalette::for_theme(app.theme).scrim;
    term.draw(|f| app.draw(f)).unwrap();
    assert!(app.modal_rect.is_none());
    assert_ne!(term.backend().buffer()[(0, 0)].bg, scrim);
    // typing "/mo" opens the command completion: a helper at the cursor, not a modal
    type_str(&mut app, &mut serve, "/mo");
    assert!(app.popup.is_some(), "the completion list is open");
    term.draw(|f| app.draw(f)).unwrap();
    assert!(app.modal_rect.is_none());
    assert_ne!(
        term.backend().buffer()[(0, 0)].bg,
        scrim,
        "the conversation stays as it is"
    );
    // while the viewer, say, is a modal
    app.clear_input();
    app.popup = None;
    app.viewer = Some(Viewer::read_only("看看", "正文"));
    term.draw(|f| app.draw(f)).unwrap();
    assert!(app.modal_rect.is_some());
    assert_eq!(term.backend().buffer()[(0, 0)].bg, scrim);
}

#[test]
fn every_dialog_hint_key_is_a_clickable_button() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let perm = |request| Permission {
        request,
        name: "bash".into(),
        detail: "rm -rf build".into(),
        reason: "deletes files".into(),
        brief: String::new(),
        rules: Vec::new(),
    };
    let click = |app: &mut App, serve: &mut Serve, r: Rect| {
        app.handle(
            Event::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: r.x + r.width - 1, // the label end counts too
                row: r.y,
                modifiers: KeyModifiers::NONE,
            }),
            serve,
        );
    };
    let button = |app: &App, code: KeyCode| {
        app.hint_buttons
            .iter()
            .find(|(_, k)| k.code == code)
            .map(|(r, _)| *r)
    };
    // permission: "n 拒绝" denies, like pressing n
    app.permission = Some(perm(1));
    term.draw(|f| app.draw(f)).unwrap();
    for code in [
        KeyCode::Char('y'),
        KeyCode::Char('n'),
        KeyCode::Char('a'),
        KeyCode::Char('c'),
    ] {
        assert!(button(&app, code).is_some(), "{code:?} has a button");
    }
    let r = button(&app, KeyCode::Char('n')).unwrap();
    click(&mut app, &mut serve, r);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["request"].as_u64(), sent["allow"].as_bool()),
        (Some(1), Some(false))
    );
    assert!(app.permission.is_none());
    // "y 允许" allows
    app.permission = Some(perm(2));
    term.draw(|f| app.draw(f)).unwrap();
    let r = button(&app, KeyCode::Char('y')).unwrap();
    click(&mut app, &mut serve, r);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["request"].as_u64(), sent["allow"].as_bool()),
        (Some(2), Some(true))
    );
    // a viewer's "esc 关闭" closes it; with no dialog open nothing is clickable
    app.viewer = Some(Viewer::read_only("看看", "正文"));
    term.draw(|f| app.draw(f)).unwrap();
    let r = button(&app, KeyCode::Esc).unwrap();
    click(&mut app, &mut serve, r);
    assert!(app.viewer.is_none());
    term.draw(|f| app.draw(f)).unwrap();
    assert!(app.hint_buttons.is_empty());
    // pickers too: "esc 取消" closes the command palette
    app.open_command_palette();
    term.draw(|f| app.draw(f)).unwrap();
    let r = button(&app, KeyCode::Esc).unwrap();
    click(&mut app, &mut serve, r);
    assert!(app.picker.is_none());
}

#[test]
fn permission_dialog_shows_brief_and_scrolls_full_command() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let mut cmd = String::from("cat >> docs/handbook.md <<'EOF'");
    for i in 0..40 {
        cmd.push_str(&format!("\n第 {i} 行内容内容内容内容"));
    }
    cmd.push_str("\nEOF");
    app.permission = Some(Permission {
        request: 1,
        name: "bash".into(),
        detail: cmd,
        reason: "deletes files".into(),
        brief: "向 docs/handbook.md 追加 40 行文本（首行：第 0 行内容）".into(),
        rules: Vec::new(),
    });
    let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let screen = |t: &mut Terminal<TestBackend>| -> String {
        t.backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol().to_string())
            .collect::<String>()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    };
    let first = screen(&mut terminal);
    assert!(first.contains("追加40行文本"), "brief leads the dialog");
    assert!(first.contains("第0行"), "first command rows visible");
    assert!(!first.contains("第39行"), "tail hidden before scrolling");
    // ↓↓ scrolls to the end of the preview
    for _ in 0..40 {
        app.key(
            crossterm::event::KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &mut serve,
        );
    }
    terminal.draw(|f| app.draw(f)).unwrap();
    assert!(
        screen(&mut terminal).contains("第39行"),
        "scrolling reveals the tail"
    );
}

#[test]
fn permission_reason_wraps_and_each_option_gets_its_own_row() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let path = "/Users/lucas/.tango/skills/doc-pdf/scripts/render.py";
    app.permission = Some(Permission {
        request: 1,
        name: "write".into(),
        detail: format!("write {path}"),
        reason: format!("writes outside the working directory: {path}"),
        brief: String::new(),
        rules: vec![format!("write:{path}")],
    });
    let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let rows: Vec<String> = (0..30)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol().to_string())
                .collect()
        })
        .collect();
    let screen = rows.join("\n");
    // the reason's tail — the end of a path wider than the frame — is drawn, not cut
    assert!(screen.contains("render.py"), "the reason wraps: {screen}");
    // y and n are on the box's rule (the title is there too); a / g / c are rows of
    // their own below it, in order — the request is part of the input box, not a modal
    let rule = app.perm_area.y as usize;
    assert!(
        rows[rule].contains('╭') && rows[rule].contains("⚠ write"),
        "the rule: {}",
        rows[rule]
    );
    let row_of = |key: char| {
        rows.iter()
            .enumerate()
            .find(|(i, r)| *i > rule && r.contains(&format!(" {key} ")))
            .map(|(i, _)| i)
            .unwrap_or_else(|| panic!("{key} not drawn:\n{}", rows.join("|\n")))
    };
    let (y, n) = (
        rows[rule].find(" y ").expect("y on the rule"),
        rows[rule].find(" n ").expect("n on the rule"),
    );
    assert!(y < n, "y before n on the rule: {y} {n}");
    let (a, g, c) = (row_of('a'), row_of('g'), row_of('c'));
    assert!(a < g && g < c, "one option per row: {a} {g} {c}");
    assert!(app.modal_rect.is_none(), "not a modal any more");
}

#[test]
fn queue_auto_append_diverts_busy_enter_to_a_steer() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // default: busy enter queues
    app.busy = true;
    app.input = "排队的话".chars().collect();
    app.key(
        crossterm::event::KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            crossterm::event::KeyEventKind::Press,
        ),
        &mut serve,
    );
    assert_eq!(app.local_queue.len(), 1, "default queues");
    // enable append mode
    app.run_slash("/queue auto append", &mut serve);
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("auto append") && l.text.contains("已开启"))
    );
    app.busy = true;
    app.input = "并入当前回合".chars().collect();
    app.key(
        crossterm::event::KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            crossterm::event::KeyEventKind::Press,
        ),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        sent["cmd"], "steer",
        "auto append steers: the turn restarts with it"
    );
    assert_eq!(sent["text"], "并入当前回合");
    assert!(app.local_queue.len() == 1, "nothing new queued");
    assert!(app.input.is_empty());
    // off restores queueing
    app.run_slash("/queue auto off", &mut serve);
    app.busy = true;
    app.input = "又一句".chars().collect();
    app.key(
        crossterm::event::KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            crossterm::event::KeyEventKind::Press,
        ),
        &mut serve,
    );
    assert_eq!(app.local_queue.len(), 2, "off queues again");
}

#[test]
fn clicking_a_user_bubble_opens_the_prompt_menu() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push_user("帮我看看这个");
    app.chat_inner_w = 80;
    app.chat_scroll_offset = 0;
    app.chat_rows = wrap_chat_rows(&["❯ 帮我看看这个".to_string()], 80);
    {
        let mut terminal = Terminal::new(TestBackend::new(80, 19)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }
    // click (press+release, no drag) inside the bubble
    let x = app
        .chat_rows
        .iter()
        .find(|r| r.user && !r.border)
        .unwrap()
        .x as u16;
    app.chat_press(0, x + 3);
    app.chat_release(0, 0, x + 3);
    assert_eq!(app.prompt_menu, None, "single click does not open the menu");
    dblclick(&mut app, 0, x + 3);
    assert_eq!(app.prompt_menu, Some(0), "menu opens anchored to the line");
    {
        let mut terminal = Terminal::new(TestBackend::new(80, 19)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }
    assert_eq!(app.prompt_menu_buttons.len(), 6, "six clickable menu rows");
    let _ = serve;
}

#[test]
fn prompt_menu_unified_hover_keys_and_click_outside() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push_user("帮我看看这个");
    app.prompt_menu = Some(0);
    app.prompt_menu_sel = 0;
    let mut t = Terminal::new(TestBackend::new(80, 19)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    assert_eq!(app.prompt_menu_buttons.len(), 6);
    // hover lights the row under the mouse and moves the pointer
    let row2 = app.prompt_menu_buttons[2].0;
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Moved,
        row2.x + 2,
        row2.y,
    );
    assert_eq!(app.prompt_menu_sel, 2, "hover selects the row");
    // ↑↓ move the same pointer
    app.key(KeyCode::Up.into(), &mut serve);
    assert_eq!(app.prompt_menu_sel, 1);
    app.key(KeyCode::Down.into(), &mut serve);
    assert_eq!(app.prompt_menu_sel, 2);
    // Enter acts on the lit row (3 = resend)
    app.key(KeyCode::Enter.into(), &mut serve);
    assert!(app.prompt_menu.is_none(), "Enter ran the action and closed");
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "prompt");
    // number hotkey still works: reopen and press 1 (copy)
    app.prompt_menu = Some(0);
    app.prompt_menu_sel = 3;
    app.key(KeyCode::Char('1').into(), &mut serve);
    assert!(app.prompt_menu.is_none());
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(txt, _)| txt.contains("已复制"))
    );
    // anchored under the bubble that was clicked, and it dims nothing
    app.prompt_menu = Some(0);
    app.prompt_menu_at = (60, 8);
    t.draw(|f| app.draw(f)).unwrap();
    assert!(app.modal_rect.is_none(), "a context menu dims nothing");
    let pop = app.prompt_menu_area;
    assert!(pop.x <= 60, "beside the column clicked: {pop:?}");
    assert!(
        (pop.y as i32 - 8).abs() <= (pop.height + 1) as i32,
        "at the bubble's row, not the middle of the screen: {pop:?}"
    );
    assert!(
        pop.x + pop.width <= 100 && pop.y + pop.height <= 20,
        "and fully on screen: {pop:?}"
    );
    // a click on the menu itself keeps it
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        pop.x + 1,
        pop.y,
    );
    assert!(app.prompt_menu.is_some(), "the menu is not outside itself");
    // a click anywhere else closes it
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        1,
        1,
    );
    assert!(app.prompt_menu.is_none(), "click outside closes");
}

#[test]
fn predicted_panel_scrolls_to_keep_the_selected_branch_visible() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.choices = Some(Choices {
        question: "Likely next replies".into(),
        preview: Vec::new(),
        options: (1..=20)
            .map(|i| ChoiceOption {
                label: format!("好，分支 {i}"),
                note: None,
                act: None,
            })
            .collect(),
        sel: 0,
        suggest: None,
        predicted: true,
        quick: false,
    });
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    for _ in 0..18 {
        app.key(
            crossterm::event::KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &mut serve,
        );
    }
    term.draw(|f| app.draw(f)).unwrap();
    let sel = app.choices.as_ref().unwrap().sel;
    assert!(
        app.choice_rows.iter().any(|(_, i)| *i == sel),
        "the selected branch must stay visible: sel={sel}, rows={:?}",
        app.choice_rows
    );
}

#[test]
#[ignore = "writes a local UI screenshot aid under /tmp/tango-shots"]
fn storage_panel_screenshot() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/storage", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let id = sent["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true, "data": {
            "categories": [
                {"id": "empty", "count": 12, "bytes": 48_000, "items": []},
                {"id": "trash", "count": 3, "bytes": 1_200_000, "items": []},
                {"id": "snapshots", "count": 41, "bytes": 384_000_000, "items": []},
                {"id": "locks", "count": 2, "bytes": 600, "items": []},
                {"id": "goals", "count": 5, "bytes": 900, "items": []}
            ], "count": 63, "bytes": 385_249_500, "trashRetentionDays": 30
        }}),
        &mut serve,
    );
    let (w, h) = (110u16, 26u16);
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let css = |c: ratatui::style::Color, default: &str| -> String {
        match c {
            ratatui::style::Color::Black => "#000000",
            ratatui::style::Color::White => "#ffffff",
            ratatui::style::Color::Gray => "#aaaaaa",
            ratatui::style::Color::DarkGray => "#555555",
            ratatui::style::Color::Red => "#ff5555",
            ratatui::style::Color::Green => "#55ff55",
            ratatui::style::Color::Yellow => "#ffff55",
            ratatui::style::Color::Blue => "#5555ff",
            ratatui::style::Color::Magenta => "#ff55ff",
            ratatui::style::Color::Cyan => "#55ffff",
            _ => default,
        }
        .to_string()
    };
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let mut html = String::from(
        "<html><body style='margin:0;background:#000;color:#ddd;font:14px/1.2 monospace'>",
    );
    for y in 0..h {
        html.push_str("<div style='white-space:pre'>");
        for x in 0..w {
            let cell = &buf[(x, y)];
            html.push_str(&format!(
                "<span style='color:{};background:{}'>{}</span>",
                css(cell.fg, "#ddd"),
                css(cell.bg, "#000"),
                esc(cell.symbol())
            ));
        }
        html.push_str("</div>");
    }
    html.push_str("</body></html>");
    std::fs::create_dir_all("/tmp/tango-shots").unwrap();
    std::fs::write("/tmp/tango-shots/storage-panel.html", html).unwrap();
}

#[test]
#[ignore = "writes a local UI screenshot aid under /tmp/tango-shots"]
fn session_manager_panel_screenshot() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/Users/lucas/tango".into());
    app.run_slash("/resume", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"total": 1265, "sessions": [
                {"id": "f8c2a4b1-17d3-4c55-9a0e-000000000001", "createdAt": "2026-12-20T09:00",
                 "ago": "3 分钟前", "messages": 34, "cwd": "/Users/lucas/tango", "name": "",
                 "topic": "auth bug: token refresh race", "current": false, "branch": "main",
                 "live": true, "pinned": false, "archived": false, "tags": ["tknet"], "idleDays": 0.0,
                 "costKnown": true, "costUsd": 0.42, "hasGoal": false},
                {"id": "0ad2040a-8182-4c55-9a0e-000000000002", "createdAt": "2026-12-19T09:00",
                 "ago": "昨天", "messages": 120, "cwd": "/Users/lucas/tango", "name": "Model 列表按分组展示",
                 "topic": "x", "current": false, "branch": "main",
                 "live": false, "pinned": true, "archived": false, "tags": ["tknet", "ui"], "idleDays": 1.2,
                 "costKnown": true, "costUsd": 3.10, "hasGoal": false},
                {"id": "7c1e9b0a-33f1-4c55-9a0e-000000000003", "createdAt": "2026-12-10T09:00",
                 "ago": "10 天前", "messages": 8, "cwd": "/Users/lucas/dev/token-gen", "name": "",
                 "topic": "定时任务 \"daily ci\" 第 42 次", "current": false, "branch": "master",
                 "live": false, "pinned": false, "archived": false, "tags": [], "idleDays": 10.1,
                 "costKnown": true, "costUsd": 0.05, "hasGoal": false},
                {"id": "aa11bb22-cc33-4c55-9a0e-000000000004", "createdAt": "2026-11-13T18:00",
                 "ago": "37 天前", "messages": 3, "cwd": "/Users/lucas/tango", "name": "",
                 "topic": "Run a shell command to list files in this repo", "current": false, "branch": "main",
                 "live": false, "pinned": false, "archived": true, "tags": [], "idleDays": 37.0,
                 "costKnown": true, "costUsd": 0.01, "hasGoal": false}
            ]}}),
            &mut serve,
        );
    // more rows so the list fills 80% of the screen (like the real store)
    let mut more: Vec<Value> = vec![];
    for i in 5..=18 {
        more.push(json!({
                "id": format!("aa11bb22-cc33-4c55-9a0e-{i:012}"),
                "createdAt": "2026-11-01T10:00", "ago": "50 天前", "messages": 6,
                "cwd": "/Users/lucas/tango", "name": "", "topic": format!("session {i}: a longer first prompt"),
                "current": false, "branch": "main", "live": false, "pinned": false,
                "archived": false, "tags": [], "idleDays": 50.0, "costKnown": true,
                "costUsd": 0.01, "hasGoal": false
            }));
    }
    let extra = session_pick_items(&json!({"sessions": more}));
    if let Some(p) = app.picker.as_mut() {
        p.items.extend(extra);
        p.session_total = 1265;
    }
    // set the idle threshold so the chip line shows it
    app.picker.as_mut().unwrap().session_idle = Some(7);
    let (w, h) = (110u16, 30u16);
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let css = |c: ratatui::style::Color, default: &str| -> String {
        match c {
            ratatui::style::Color::Black => "#000000",
            ratatui::style::Color::White => "#ffffff",
            ratatui::style::Color::Gray => "#aaaaaa",
            ratatui::style::Color::DarkGray => "#555555",
            ratatui::style::Color::Red => "#ff5555",
            ratatui::style::Color::Green => "#55ff55",
            ratatui::style::Color::Yellow => "#ffff55",
            ratatui::style::Color::Blue => "#5555ff",
            ratatui::style::Color::Magenta => "#ff55ff",
            ratatui::style::Color::Cyan => "#55ffff",
            _ => default,
        }
        .to_string()
    };
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let mut html = String::from(
        "<html><body style='margin:0;background:#000;color:#ddd;font:14px/1.2 monospace'>",
    );
    for y in 0..h {
        html.push_str("<div style='white-space:pre'>");
        for x in 0..w {
            let cell = &buf[(x, y)];
            html.push_str(&format!(
                "<span style='color:{};background:{}'>{}</span>",
                css(cell.fg, "#ddd"),
                css(cell.bg, "#000"),
                esc(cell.symbol())
            ));
        }
        html.push_str("</div>");
    }
    html.push_str("</body></html>");
    std::fs::create_dir_all("/tmp/tango-shots").unwrap();
    std::fs::write("/tmp/tango-shots/session-manager.html", html).unwrap();

    // the tag edit state: ctrl+t on the pinned row (its tags fill the query line)
    app.picker.as_mut().unwrap().sel = 1;
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
        &mut serve,
    );
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let mut html = String::from(
        "<html><body style='margin:0;background:#000;color:#ddd;font:14px/1.2 monospace'>",
    );
    for y in 0..h {
        html.push_str("<div style='white-space:pre'>");
        for x in 0..w {
            let cell = &buf[(x, y)];
            html.push_str(&format!(
                "<span style='color:{};background:{}'>{}</span>",
                css(cell.fg, "#ddd"),
                css(cell.bg, "#000"),
                esc(cell.symbol())
            ));
        }
        html.push_str("</div>");
    }
    html.push_str("</body></html>");
    std::fs::write("/tmp/tango-shots/session-manager-tags.html", html).unwrap();
}

#[test]
#[ignore = "writes a local UI screenshot aid under /tmp/tango-shots"]
fn predict_branch_panel_screenshot() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    app.choices = Some(Choices {
        question: "Likely next replies · picking one sends it".into(),
        preview: Vec::new(),
        options: vec![
            ChoiceOption {
                label: "好，现在接着做 P1".into(),
                note: None,
                act: None,
            },
            ChoiceOption {
                label: "好，先起栈把 E2E 跑一遍验收 P0".into(),
                note: None,
                act: None,
            },
        ],
        sel: 0,
        suggest: None,
        predicted: true,
        quick: false,
    });
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let css = |c: ratatui::style::Color, default: &str| -> String {
        match c {
            ratatui::style::Color::Black => "#000000",
            ratatui::style::Color::White => "#ffffff",
            ratatui::style::Color::Gray => "#aaaaaa",
            ratatui::style::Color::DarkGray => "#555555",
            ratatui::style::Color::Red => "#ff5555",
            ratatui::style::Color::Green => "#55ff55",
            ratatui::style::Color::Yellow => "#ffff55",
            ratatui::style::Color::Blue => "#5555ff",
            ratatui::style::Color::Magenta => "#ff55ff",
            ratatui::style::Color::Cyan => "#55ffff",
            _ => default,
        }
        .to_string()
    };
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let mut html = String::from(
        "<html><body style='margin:0;background:#000;color:#ddd;font:14px/1.2 monospace'>",
    );
    for y in 0..24 {
        html.push_str("<div style='white-space:pre'>");
        for x in 0..100 {
            let cell = &buf[(x, y)];
            html.push_str(&format!(
                "<span style='color:{};background:{}'>{}</span>",
                css(cell.fg, "#ddd"),
                css(cell.bg, "#000"),
                esc(cell.symbol())
            ));
        }
        html.push_str("</div>");
    }
    html.push_str("</body></html>");
    std::fs::create_dir_all("/tmp/tango-shots").unwrap();
    std::fs::write("/tmp/tango-shots/predict-branches.html", html).unwrap();
}

#[test]
fn quick_reply_panel_takes_number_hotkeys() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.open_quick_picker();
    assert!(
        app.picker.is_none(),
        "no picker: the choices panel shows it"
    );
    // 4 = 做完为止 (keep going); 2 is now 下个待办
    app.key(KeyCode::Char('4').into(), &mut serve);
    assert!(app.choices.is_none(), "the number picked and closed");
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "prompt");
    assert_eq!(sent["text"], KEEP_GOING_PROMPT);
    // 1 = 下一步
    app.busy = false;
    app.open_quick_picker();
    app.key(KeyCode::Char('1').into(), &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["text"], NEXT_PROMPT);
    // Enter on the lit first row does the same
    app.busy = false;
    app.open_quick_picker();
    app.key(KeyCode::Enter.into(), &mut serve);
    assert!(app.choices.is_none());
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["text"], NEXT_PROMPT);
    // while a turn runs a pick queues instead of interrupting
    app.busy = true;
    app.open_quick_picker();
    app.key(KeyCode::Char('5').into(), &mut serve);
    assert_eq!(app.local_queue.last().unwrap().text, RETRY_PROMPT);
}
#[test]
fn quick_reply_rows_show_their_number_and_the_whole_note() {
    use ratatui::{Terminal, backend::TestBackend};
    with_lang(crate::lang::Lang::En, || {
        let mut app = App::new();
        let mut serve = Serve::mock();
        app.open_quick_picker();
        let mut t = Terminal::new(TestBackend::new(100, 34)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let screen: String = (0..34)
            .map(|y| {
                (0..100)
                    .map(|x| t.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        // every row carries the digit that picks it (1-based), before its label
        for (n, label) in [
            "next",
            "next todo",
            "go ahead",
            "all the way",
            "retry",
            "plan first",
        ]
        .iter()
        .enumerate()
        {
            let num = format!("{}. ", n + 1);
            // the rows sit inside the input box: past its left spine and the gap
            let row = screen
                .lines()
                .find(|r| {
                    r.trim_start()
                        .trim_start_matches('│')
                        .trim_start()
                        .starts_with(&num)
                        && r.contains(label)
                })
                .unwrap_or_else(|| panic!("no numbered row for {label}: {screen}"));
        }
        // the longest note is fully present (it used to be cut short)
        assert!(
            screen.contains("No checkpoint questions; report when it is done"),
            "full note shown: {screen}"
        );
        assert!(
            screen.contains("One concrete suggestion"),
            "next note shown: {screen}"
        );
        // one place, one look: at the left edge, the chat above it, nothing centered
        let pop = app.choice_rows[0].0;
        assert_eq!(pop.x, INPUT_X, "where the input box's text starts");
        assert!(app.modal_rect.is_none(), "a panel, not a modal");
        let _ = serve;
    });
}

#[test]
fn quick_reply_next_todo_works_on_the_first_open_note() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/todo 修复登录 bug", &mut serve);
    app.todo_manage = false; // the picker is opened from the idle rule, not the dialog
    app.open_quick_picker();
    // the todo row previews the first open note
    let todo = app
        .choices
        .as_ref()
        .unwrap()
        .options
        .iter()
        .find(|o| o.act == Some(QuickAct::Todo))
        .unwrap();
    assert!(
        todo.note.as_deref().unwrap().contains("修复登录 bug"),
        "note previews the task: {:?}",
        todo.note
    );
    // 2 = 下个待办: it sends the note as a prompt; the note stays while it is worked
    app.key(KeyCode::Char('2').into(), &mut serve);
    assert!(app.choices.is_none());
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "prompt");
    assert!(sent["text"].as_str().unwrap().starts_with("修复登录 bug"));
    // the ?done instruction goes to the model only; the chat (and the history redraw,
    // through `display`) shows the note as written
    assert!(
        sent["text"].as_str().unwrap().contains("?done"),
        "the model is told how to finish"
    );
    assert_eq!(sent["display"], "修复登录 bug");
    let row = app
        .lines
        .iter()
        .rev()
        .find(|l| l.tone == Tone::User)
        .unwrap();
    assert!(
        row.text.contains("修复登录 bug")
            && !row.text.contains("?done")
            && !row.text.contains("待办任务"),
        "{:?}",
        row.text
    );
    assert_eq!(app.todos.len(), 1, "the note stays while it is worked");
    assert_eq!(app.working_todo.as_deref(), Some("修复登录 bug"));
    // the model judges it finished (?done) → it leaves the list
    app.stream = "完成。?done".into();
    app.commit_stream();
    assert!(app.todos.is_empty());
    // no open todo left: picking it again says so and sends nothing
    app.busy = false;
    app.open_quick_picker();
    let n = serve.sent.len();
    app.key(KeyCode::Char('2').into(), &mut serve);
    assert_eq!(serve.sent.len(), n, "nothing to work on");
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("没有未完成的待办"))
    );
}

#[test]
fn prompt_menu_actions_copy_resend_quote_and_edit() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push_user("第一行\n第二行");
    app.prompt_menu = Some(0);
    // 1 复制原文: ⏎ restored, ❯ stripped — the flattened form is what chat holds
    app.prompt_menu_copy(&mut serve);
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("已复制") && t.contains("第一行")),
        "copy confirms with the original text"
    );
    // 3 原样重发: submits the restored original
    app.prompt_menu = Some(0);
    app.prompt_menu_resend(&mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "prompt");
    assert_eq!(sent["text"], "第一行\n第二行");
    // 4 引用: preloads a quote head into the input
    app.prompt_menu = Some(0);
    app.prompt_menu_quote();
    let typed: String = app.input.iter().collect();
    assert!(typed.starts_with("关于「第一行"), "{typed}");
    assert!(app.prompt_menu.is_none(), "actions close the menu");
    // 5 截断此前上下文 asks the timeline first, then cut_context — not a rewind
    app.prompt_menu = Some(0);
    app.prompt_menu_cut_context(&mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "timeline");
    let cut_tid = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": cut_tid, "ok": true, "data": {"nodes": [
                {"entryIndex": 3, "ts": "t", "firstLine": "第一行第二行", "hasSnapshot": false, "orphaned": false}
            ]}}),
            &mut serve,
        );
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "cut_context", "{sent}");
    assert_eq!(sent["entryIndex"], 3);
    // 2 编辑重发 asks the timeline first, then editlast with that entry
    app.prompt_menu = Some(0);
    app.prompt_menu_edit(&mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "timeline");
    let tid = sent["id"].as_u64().unwrap();
    // the timeline reply carries the turn (matched by first line)…
    app.frame(
            json!({"type": "result", "id": tid, "ok": true, "data": {"nodes": [
                {"entryIndex": 3, "ts": "t", "firstLine": "第一行第二行", "hasSnapshot": false, "orphaned": false}
            ]}}),
            &mut serve,
        );
    // …editlast goes straight to that entry…
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "editlast");
    assert_eq!(sent["entryIndex"], 3);
    let eid = sent["id"].as_u64().unwrap();
    // …and the rewound prompt comes back into the input box
    app.frame(
        json!({"type": "result", "id": eid, "ok": true,
                   "data": {"prompt": "第一行\n第二行", "turnDropped": 1}}),
        &mut serve,
    );
    let typed: String = app.input.iter().collect();
    assert_eq!(typed, "第一行\n第二行");
}

#[test]
fn prompt_menu_cut_context_sends_cut_context_not_rewind() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push_user("新的起点\n第二行");
    app.prompt_menu = Some(0);
    app.prompt_menu_at = (40, 6);
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('5'), KeyModifiers::NONE),
        &mut serve,
    );
    let timeline: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(timeline["cmd"], "timeline");
    let tid = timeline["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": tid, "ok": true, "data": {"nodes": [
                {"entryIndex": 7, "ts": "t", "firstLine": "新的起点第二行", "hasSnapshot": false, "orphaned": false}
            ]}}),
            &mut serve,
        );
    let cut: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(cut["cmd"], "cut_context", "{cut}");
    assert_eq!(cut["entryIndex"], 7);
    assert_eq!(
        serve
            .sent
            .iter()
            .filter(|s| s.contains("\"cut_context\""))
            .count(),
        1,
        "one cut request, no rewind"
    );
}

#[test]
fn prompt_menu_rewind_to_here_rolls_back_without_touching_the_input() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push_user("第一行\n第二行");
    app.prompt_menu = Some(0);
    // 5 回滚到这里: timeline first, then rewind (not editlast) to that entry
    app.prompt_menu_rewind(&mut serve);
    assert!(app.prompt_menu.is_none(), "the action closes the menu");
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "timeline");
    let tid = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": tid, "ok": true, "data": {"nodes": [
                {"entryIndex": 3, "ts": "t", "firstLine": "第一行第二行", "hasSnapshot": false, "orphaned": false}
            ]}}),
            &mut serve,
        );
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "rewind", "rewind, not editlast");
    assert_eq!(sent["entryIndex"], 3);
    let rid = sent["id"].as_u64().unwrap();
    // the rewind result flows through the existing Rewind handler
    app.frame(
        json!({"type": "result", "id": rid, "ok": true,
                   "data": {"codeRestored": true, "deleted": ["a.txt"], "kept": []}}),
        &mut serve,
    );
    let typed: String = app.input.iter().collect();
    assert!(
        typed.is_empty(),
        "a clean rewind does not preload the prompt: {typed}"
    );
    // a second 编辑重发 after it still goes the editlast way (the flag resets)
    app.prompt_menu = Some(0);
    app.prompt_menu_edit(&mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "timeline");
    let tid2 = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": tid2, "ok": true, "data": {"nodes": [
                {"entryIndex": 3, "ts": "t", "firstLine": "第一行第二行", "hasSnapshot": false, "orphaned": false}
            ]}}),
            &mut serve,
        );
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "editlast");
}
