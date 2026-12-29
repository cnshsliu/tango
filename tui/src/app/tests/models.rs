use super::*;

#[test]
fn model_picker_filter_is_fuzzy_across_words() {
    let items = vec![
        PickItem {
            group: "智谱".into(),
            id: "zhipu-plan/glm-5.4".into(),
            label: "zhipu-plan/glm-5.4".into(),
            note: String::new(),
            warn: false,
            current: true,
        },
        PickItem {
            group: "智谱".into(),
            id: "zhipu-plan/glm-5.3".into(),
            label: "zhipu-plan/glm-5.3".into(),
            note: String::new(),
            warn: false,
            current: false,
        },
        PickItem {
            group: "apikeyfan".into(),
            id: "apikeyfan/claude-opus-5-5".into(),
            label: "apikeyfan/claude-opus-5-5".into(),
            note: String::new(),
            warn: false,
            current: false,
        },
    ];
    let mut picker = Picker::new(PickerKind::Model, items);
    let ids = |p: &Picker| {
        p.filtered_items()
            .iter()
            .map(|i| i.id.clone())
            .collect::<Vec<_>>()
    };
    // subsequence: separators may be skipped
    picker.query = "glm54".into();
    assert_eq!(ids(&picker), vec!["zhipu-plan/glm-5.4"]);
    // plain substring still works, case-insensitive
    picker.query = "GLM-5.3".into();
    assert_eq!(ids(&picker), vec!["zhipu-plan/glm-5.3"]);
    // every word must match (id, label or note)
    picker.query = "afn opus".into();
    assert_eq!(ids(&picker), vec!["apikeyfan/claude-opus-5-5"]);
    picker.query = "zhi glm 5.4".into();
    assert_eq!(ids(&picker), vec!["zhipu-plan/glm-5.4"]);
    picker.query = "afn glm".into();
    assert_eq!(ids(&picker), Vec::<String>::new());
    // notes are searched too
    picker.query = String::new();
    picker.items[1].note = "订阅套餐 Subscription".into();
    picker.query = "subscri".into();
    assert_eq!(ids(&picker), vec!["zhipu-plan/glm-5.3"]);
}

#[test]
fn theme_picker_applies_the_saved_theme_immediately() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/theme", &mut serve);
    assert_eq!(app.picker.as_ref().map(|p| p.kind), Some(PickerKind::Theme));
    app.picker.as_mut().unwrap().sel = 1;
    app.accept_picker(&mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "set_theme");
    assert_eq!(sent["theme"], "light");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"theme": "light"}}),
        &mut serve,
    );
    assert!(app.theme.light);
}

#[test]
fn mouse_command_emits_a_terminal_capture_request() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/mouse off", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "set_mouse");
    assert_eq!(sent["mouse"], false);
    assert_eq!(app.mouse_capture, Some(false));
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"mouse": false}}),
        &mut serve,
    );
    assert!(!app.mouse);
}

#[test]
fn diff_command_opens_a_read_only_patch_viewer() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.scroll_back = 4;
    app.run_slash("/diff", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "diff");
    assert_eq!(sent["staged"], false);
    app.frame(
        json!({
            "type": "result", "id": sent["id"], "ok": true,
            "data": {"diff": "@@ -1 +1,2 @@\n old\n+new", "staged": false}
        }),
        &mut serve,
    );
    let viewer = app.viewer.as_ref().unwrap();
    assert!(viewer.read_only);
    assert!(viewer.text.contains("+new"));
    assert_eq!(app.scroll_back, 4);
}

#[test]
fn btw_streams_only_into_a_separate_read_only_dialog() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/btw why did it fail?", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "btw");
    assert_eq!(sent["text"], "why did it fail?");
    assert!(app.viewer.as_ref().unwrap().read_only);
    assert!(app.lines.is_empty());

    app.frame(
        json!({
            "type": "btw_stream", "id": sent["id"],
            "event": {"type": "text", "delta": "side answer"}
        }),
        &mut serve,
    );
    assert_eq!(app.viewer.as_ref().unwrap().text, "side answer");
    assert!(app.lines.is_empty());
    app.frame(
        json!({
            "type": "result", "id": sent["id"], "ok": true,
            "data": {"text": "complete side answer"}
        }),
        &mut serve,
    );
    assert_eq!(app.viewer.as_ref().unwrap().text, "complete side answer");
    assert!(app.lines.is_empty());
}

/// `/solo <prompt>`: the prompt alone, no context — served by the `solo` command, streamed
/// into the same read-only side viewer as /btw and never written to the session.
#[test]
fn solo_sends_only_the_prompt_and_renders_in_the_side_viewer() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/solo what is 2+2?", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "solo");
    assert_eq!(sent["text"], "what is 2+2?");
    assert!(app.viewer.as_ref().unwrap().read_only);
    assert!(app.lines.is_empty());
    app.frame(
        json!({
            "type": "btw_stream", "id": sent["id"],
            "event": {"type": "text", "delta": "4"}
        }),
        &mut serve,
    );
    assert_eq!(app.viewer.as_ref().unwrap().text, "4");
    app.frame(
        json!({
            "type": "result", "id": sent["id"], "ok": true,
            "data": {"text": "4"}
        }),
        &mut serve,
    );
    assert_eq!(app.viewer.as_ref().unwrap().text, "4");
    assert!(app.lines.is_empty());
    // bare: usage only, no command
    serve.sent.clear();
    app.run_slash("/solo", &mut serve);
    assert!(serve.sent.is_empty(), "{:?}", serve.sent);
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("用法") || l.text.contains("usage"))
    );
}

/// `/solo-sys <prompt>`: with the system prompt but still no history or tools — served by
/// `solo_sys`, rendered in the same read-only side viewer.
#[test]
fn solo_sys_sends_the_prompt_with_the_system_prompt_in_the_side_viewer() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/solo-sys what is tango?", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "solo_sys");
    assert_eq!(sent["text"], "what is tango?");
    assert!(app.viewer.as_ref().unwrap().read_only);
    assert!(app.lines.is_empty());
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"text": "a work agent"}}),
        &mut serve,
    );
    assert_eq!(app.viewer.as_ref().unwrap().text, "a work agent");
    assert!(app.lines.is_empty());
    serve.sent.clear();
    app.run_slash("/solo-sys", &mut serve);
    assert!(serve.sent.is_empty(), "{:?}", serve.sent);
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("用法") || l.text.contains("usage"))
    );
}

/// `/cut <prompt>`: /clear first (a fresh session), then the prompt goes out as its first
/// turn only once the new serve's `hello` is in.
#[test]
fn cut_clears_first_then_sends_the_prompt_with_the_new_session_hello() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.session_full = "old-0001".into();
    app.push("old context", Tone::Muted);
    app.run_slash("/cut hello there", &mut serve);
    assert_eq!(app.respawn, Some(None), "cut clears first (a new session)");
    assert!(
        serve.sent.iter().all(|s| {
            serde_json::from_str::<Value>(s).unwrap()["cmd"].as_str() != Some("prompt")
        }),
        "no prompt before the new serve is up: {:?}",
        serve.sent
    );
    assert_eq!(app.cut_prompt.as_deref(), Some("hello there"));
    app.frame(
        json!({
            "type": "hello", "sessionId": "new-0002", "model": "mock/mock",
            "mode": "ask", "editor": "vim", "keys": {}, "tools": []
        }),
        &mut serve,
    );
    assert!(app.cut_prompt.is_none(), "consumed once");
    let prompt = serve
        .sent
        .iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .find(|v| v["cmd"] == "prompt")
        .expect("the prompt went out after hello");
    assert_eq!(prompt["text"], "hello there");
    // bare: usage only, no respawn
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/cut", &mut serve);
    assert_eq!(app.respawn, None);
    assert!(serve.sent.is_empty(), "{:?}", serve.sent);
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("用法") || l.text.contains("usage"))
    );
}

/// Side questions (/btw, /recap) stream over the same transport as a turn, so a hub retry
/// sends `reset` between the discarded partial and the retried answer. The viewer must drop
/// the partial, or the retry is appended under it.
#[test]
fn a_btw_reset_clears_the_partial_so_the_retry_is_not_duplicated() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/btw why did it fail?", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    app.frame(
        json!({
            "type": "btw_stream", "id": sent["id"],
            "event": {"type": "text", "delta": "half an"}
        }),
        &mut serve,
    );
    assert_eq!(app.viewer.as_ref().unwrap().text, "half an");
    app.frame(
        json!({
            "type": "btw_stream", "id": sent["id"],
            "event": {"type": "reset", "reason": "api_error: unavailable"}
        }),
        &mut serve,
    );
    assert_eq!(app.viewer.as_ref().unwrap().text, "", "the partial is void");
    app.frame(
        json!({
            "type": "btw_stream", "id": sent["id"],
            "event": {"type": "text", "delta": "the real answer"}
        }),
        &mut serve,
    );
    assert_eq!(
        app.viewer.as_ref().unwrap().text,
        "the real answer",
        "only the retried answer is shown, no duplicated half"
    );
    assert!(app.lines.is_empty());
}

/// A btw_stream belongs to one side question: a reset for another id, or arriving while a
/// different dialog owns the viewer, must leave that viewer's text untouched.
#[test]
fn a_btw_reset_for_another_id_or_title_does_not_clear_the_viewer() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/btw why did it fail?", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    app.frame(
        json!({
            "type": "btw_stream", "id": sent["id"],
            "event": {"type": "text", "delta": "half an answer"}
        }),
        &mut serve,
    );
    assert_eq!(app.viewer.as_ref().unwrap().text, "half an answer");

    // a stale reset from another side question: wrong id
    app.frame(
        json!({
            "type": "btw_stream", "id": sent["id"].as_u64().unwrap() + 999,
            "event": {"type": "reset", "reason": "api_error: unavailable"}
        }),
        &mut serve,
    );
    assert_eq!(
        app.viewer.as_ref().unwrap().text,
        "half an answer",
        "a reset with a mismatched id leaves the viewer alone"
    );

    // the viewer now belongs to a different dialog: title mismatch
    let title = app.viewer.as_ref().unwrap().title.clone();
    app.btw_title = Some(format!("{title} (another)"));
    app.frame(
        json!({
            "type": "btw_stream", "id": sent["id"],
            "event": {"type": "reset", "reason": "api_error: unavailable"}
        }),
        &mut serve,
    );
    assert_eq!(
        app.viewer.as_ref().unwrap().text,
        "half an answer",
        "a reset whose title does not match the viewer leaves it alone"
    );
}

#[test]
fn ctrl_c_interrupts_while_a_vim_command_line_is_active() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.vim = true;
    app.edit_mode = EditMode::Normal;
    app.busy = true;
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE),
        &mut serve,
    );
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "interrupt");
}

#[test]
fn ctrl_c_on_an_empty_idle_input_asks_once_then_quits() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let ctrl_c = crossterm::event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let key = |c| crossterm::event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    // with text, Ctrl+C only clears the input
    app.key(key('h'), &mut serve);
    app.key(ctrl_c, &mut serve);
    assert!(app.input.is_empty() && !app.quit);
    assert_eq!(
        app.work_text(),
        App::idle_text(),
        "clearing does not arm the exit"
    );
    // first press on the empty input: the rule shows the hint, nothing quits
    app.key(ctrl_c, &mut serve);
    assert!(!app.quit);
    assert_eq!(app.work_text(), exit_hint());
    // any other key cancels it
    app.key(key('x'), &mut serve);
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        &mut serve,
    );
    assert_eq!(app.work_text(), App::idle_text());
    // two presses in a row quit
    app.key(ctrl_c, &mut serve);
    app.key(ctrl_c, &mut serve);
    assert!(app.quit);
    // an expired first press only re-arms
    let mut app = App::new();
    app.exit_armed = Some(std::time::Instant::now() - EXIT_WINDOW);
    app.key(ctrl_c, &mut serve);
    assert!(!app.quit);
    assert_eq!(app.work_text(), exit_hint());
    // while a turn runs, an empty-input Ctrl+C still interrupts and never quits
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.key(ctrl_c, &mut serve);
    app.key(ctrl_c, &mut serve);
    assert!(!app.quit);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "interrupt");
}

#[test]
fn typing_model_rereads_the_catalog() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    for c in "/model ".chars() {
        app.key(
            crossterm::event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            &mut serve,
        );
    }
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "models");
    // still in flight: typing the id does not ask again
    let n = serve.sent.len();
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
        &mut serve,
    );
    assert_eq!(serve.sent.len(), n);
    app.frame(
            json!({"type":"result","id":sent["id"],"ok":true,"data":{"models":[{"id":"zhipu-plan/glm-5.4"}]}}),
            &mut serve,
        );
    assert_eq!(app.arg_models, vec!["zhipu-plan/glm-5.4"]);
}

#[test]
fn fatal_serve_error_is_the_exit_line() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let message =
        "unknown model \"zhipu-plan/glm-5.4\". Run `tango --models` to list what is available.";
    app.handle(
        Event::Server(
            0,
            json!({"type": "error", "fatal": true, "message": message}).into(),
        ),
        &mut serve,
    );
    assert!(app.handle(Event::Gone(0), &mut serve));
    assert_eq!(app.err.as_deref(), Some(message));

    let mut app = App::new();
    with_lang(crate::lang::Lang::En, || {
        assert!(app.handle(Event::Gone(0), &mut serve));
    });
    assert_eq!(app.err.as_deref(), Some("tango serve exited"));
}

#[test]
fn interrupt_hammering_says_it_once() {
    // with and without a queued prompt, every press resends the command but the
    // transcript keeps one "[interrupt requested]" line
    let ctrl_c = crossterm::event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    for queued in [false, true] {
        let mut app = App::new();
        let mut serve = Serve::mock();
        app.busy = true;
        if queued {
            app.local_queue.push(QueuedPrompt::text_only("下一问"));
        }
        for _ in 0..8 {
            app.key(ctrl_c, &mut serve);
        }
        assert_eq!(serve.sent.len(), 8);
        let said = app
            .lines
            .iter()
            .filter(|l| l.text == t("[已请求中断]", "[interrupt requested]"))
            .count();
        assert_eq!(said, 1, "queued={queued}");
    }
}

#[test]
fn btw_marks_busy_and_interrupts_like_a_prompt() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/btw why?", &mut serve);
    assert!(app.busy);
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        &mut serve,
    );
    let interrupt: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(interrupt["cmd"], "interrupt");
    let id: u64 = serve.sent[0].parse::<Value>().unwrap()["id"]
        .as_u64()
        .unwrap();
    app.frame(
        json!({ "type": "result", "id": id, "ok": false, "error": "aborted" }),
        &mut serve,
    );
    assert!(!app.busy);
}

#[test]
fn btw_answer_reappears_when_the_viewer_was_closed() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/btw why?", &mut serve);
    let id: u64 = serve.sent[0].parse::<Value>().unwrap()["id"]
        .as_u64()
        .unwrap();
    app.viewer = None; // closed while the answer was still streaming
    app.frame(
        json!({
            "type": "result", "id": id, "ok": true,
            "data": {"text": "the answer"}
        }),
        &mut serve,
    );
    let viewer = app.viewer.expect("the answer must not be dropped");
    assert!(viewer.read_only);
    assert_eq!(viewer.text, "the answer");
    assert_eq!(serve.sent.len(), 1); // nothing entered the session
}

#[test]
fn slash_search_stays_transcript_only() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.viewer = Some(Viewer::read_only("工作区 diff", "x"));
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
        &mut serve,
    );
    assert!(!app.viewer.as_ref().unwrap().search_input);
    app.viewer = Some(Viewer::transcript("Transcript", "x", vec![]));
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
        &mut serve,
    );
    assert!(app.viewer.as_ref().unwrap().search_input);
}

#[test]
fn vertical_moves_never_rest_inside_a_collapsed_paste() {
    let mut app = App::new();
    app.input = "abc\npaste".chars().collect();
    app.pastes.push(PastedSpan {
        start: 4,
        end: 9,
        id: 1,
        extra_lines: 2,
        image: None,
        expanded: false,
    });
    app.cursor = 3;
    app.move_input_vertical(true);
    assert!(
        app.pastes
            .iter()
            .all(|p| app.cursor <= p.start || app.cursor >= p.end)
    );
    assert_eq!(app.cursor, 4);
}

#[test]
fn double_click_expands_and_collapses_a_pasted_text_chip() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.insert_paste(&"x".repeat(300));
    assert_eq!(app.pastes.len(), 1);
    assert!(!app.pastes[0].expanded);
    let rendered = app.rendered_input().text;
    assert!(
        rendered.contains("粘贴文本") || rendered.contains("Pasted text"),
        "chip label: {rendered}"
    );
    assert!(
        !rendered.contains(&"x".repeat(50)),
        "collapsed hides the text"
    );
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let y = app.input_text_top();
    let x = INPUT_X + 2;
    let click = |app: &mut App, serve: &mut Serve| {
        mouse(app, serve, MouseEventKind::Down(MouseButton::Left), x, y);
        mouse(app, serve, MouseEventKind::Up(MouseButton::Left), x, y);
    };
    // first click anchors, second within the window is the double-click → expand
    click(&mut app, &mut serve);
    click(&mut app, &mut serve);
    assert!(app.pastes[0].expanded, "double-click expands the chip");
    assert!(
        app.rendered_input().text.contains(&"x".repeat(50)),
        "expanded shows the raw text"
    );
    // double-click again collapses it back
    app.input_last_click = None;
    click(&mut app, &mut serve);
    click(&mut app, &mut serve);
    assert!(!app.pastes[0].expanded, "double-click again collapses");
    assert!(!app.rendered_input().text.contains(&"x".repeat(50)));
    // the raw input always kept the full text (it is what gets sent)
    assert_eq!(app.input.iter().filter(|c| **c == 'x').count(), 300);
}

#[test]
fn a_range_touching_part_of_a_paste_consumes_the_whole_block() {
    let mut app = App::new();
    app.input = "abPASTEDcd".chars().collect();
    app.pastes.push(PastedSpan {
        start: 2,
        end: 8,
        id: 1,
        extra_lines: 0,
        image: None,
        expanded: false,
    });
    app.replace_input_range(3, 5, &['x']);
    assert_eq!(app.input.iter().collect::<String>(), "abxcd");
    assert!(app.pastes.is_empty());
}

#[test]
fn vim_toggle_survives_a_serve_respawn() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/vim on", &mut serve);
    assert!(app.vim);
    app.frame(
        json!({
            "type": "hello", "sessionId": "12345678", "model": "mock/mock",
            "mode": "ask", "editor": "default", "tools": []
        }),
        &mut serve,
    );
    assert!(app.vim);
}

#[test]
fn rewind_opens_a_filterable_timeline_and_sends_rewind_on_enter() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/rewind", &mut serve);
    assert_eq!(serve.sent.len(), 1);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "timeline");

    app.frame(json!({
            "type": "result", "id": sent["id"], "ok": true,
            "data": {"nodes": [
                {"entryIndex": 1, "ts": "2026-11-16T10:00:00Z", "firstLine": "fix the bug", "hasSnapshot": true},
                {"entryIndex": 9, "ts": "2026-11-16T11:00:00Z", "firstLine": "refactor it", "hasSnapshot": false}
            ]}
        }), &mut serve);
    assert!(app.picker.as_ref().unwrap().kind == PickerKind::Timeline);
    let picker = app.picker.as_ref().unwrap();
    assert_eq!(picker.items.len(), 2);
    // newest on top, cursor on it; labels keep the chronological #index
    assert!(
        picker.items[0].label.starts_with("#1 ·") && picker.items[0].label.contains("refactor it")
    );
    assert!(picker.items[0].note.contains("无代码快照"));
    assert!(
        picker.items[1].label.starts_with("#0 ·") && picker.items[1].label.contains("fix the bug")
    );
    assert_eq!(picker.sel, 0);

    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    assert!(app.picker.is_none());
    assert_eq!(serve.sent.len(), 2);
    let rew: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(rew["cmd"], "rewind");
    assert_eq!(
        rew["entryIndex"], 9,
        "Enter on the default cursor rewinds to the newest node"
    );
}

#[test]
fn undo_redo_branch_report_restore_results_in_chat() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/undo", &mut serve);
    let id: u64 = serve.sent[0].parse::<Value>().unwrap()["id"]
        .as_u64()
        .unwrap();
    app.frame(json!({
            "type": "result", "id": id, "ok": true,
            "data": {"codeRestored": true, "restored": 12, "deleted": ["x.ts"], "kept": ["handmade.txt"]}
        }), &mut serve);
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("undo") && l.text.contains("x.ts"))
    );
    assert!(app.lines.iter().any(|l| l.text.contains("handmade")));

    app.run_slash("/redo", &mut serve);
    let sent2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent2["cmd"], "redo");
    app.run_slash("/branch", &mut serve);
    let sent3: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    assert_eq!(sent3["cmd"], "branch");
}
