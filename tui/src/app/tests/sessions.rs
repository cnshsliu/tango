use super::*;

#[test]
fn clear_starts_a_fresh_session_and_keeps_the_back_path() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.session_full = "old-0001".into();
    app.push("old context", Tone::Muted);

    app.run_slash("/clear", &mut serve);

    // `/clear` uses the real new-session switch, so the serve process starts a
    // fresh session instead of merely hiding the old model transcript.
    assert_eq!(app.respawn, Some(None));
    assert_eq!(app.nav_back, vec!["old-0001".to_string()]);
    assert!(app.nav_forward.is_empty());
    assert!(
        app.lines
            .iter()
            .all(|line| !line.text.contains("old context"))
    );
    assert!(
        app.lines
            .iter()
            .any(|line| line.text.contains("context cleared") || line.text.contains("上下文"))
    );

    app.session_full = "new-0002".into();
    app.run_slash("/back", &mut serve);
    assert_eq!(app.respawn, Some(Some("old-0001".into())));
}

#[test]
fn back_and_forward_walk_the_session_history() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.session_full = "parent-0001".into();
    app.run_slash("/resume sub-0002", &mut serve);
    // the id is resolved by serve first; the switch follows its answer
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "session_resolve");
    assert_eq!(app.respawn, None);
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"id": "sub-0002"}}),
        &mut serve,
    );
    assert_eq!(app.respawn.take(), Some(Some("sub-0002".into())));
    app.session_full = "sub-0002".into(); // hello from the new serve
    app.run_slash("/back", &mut serve);
    assert_eq!(app.respawn.take(), Some(Some("parent-0001".into())));
    app.session_full = "parent-0001".into();
    app.run_slash("/back", &mut serve);
    assert_eq!(app.respawn, None, "nothing further back");
    app.run_slash("/forward", &mut serve);
    assert_eq!(app.respawn.take(), Some(Some("sub-0002".into())));
    app.session_full = "sub-0002".into();
    app.run_slash("/back", &mut serve);
    app.session_full = "parent-0001".into();
    // a fresh switch drops the forward entry, like a browser
    app.run_slash("/new", &mut serve);
    assert_eq!(app.respawn.take(), Some(None));
    app.session_full = "fresh-0003".into();
    app.run_slash("/forward", &mut serve);
    assert_eq!(app.respawn, None);
    app.run_slash("/back", &mut serve);
    assert_eq!(app.respawn.take(), Some(Some("parent-0001".into())));
}

#[test]
fn fork_result_triggers_a_session_respawn() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/fork alt", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "fork");
    assert_eq!(sent["name"], "alt");
    let id = sent["id"].as_u64().unwrap();
    app.frame(
        json!({
            "type": "result", "id": id, "ok": true,
            "data": {"sessionId": "forked-123", "name": "alt"}
        }),
        &mut serve,
    );
    // a respawn is requested with the fork's session id, like /resume switching
    assert_eq!(app.respawn, Some(Some("forked-123".into())));
}

#[test]
fn send_command_parses_and_reports_delivery() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/send abc123 测试跑完了，可以合并了", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "send");
    assert_eq!(sent["session"], "abc123");
    assert_eq!(sent["text"], "测试跑完了，可以合并了");

    // closed target: queued, delivered on its next open
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"to": "abc12345-x", "targetLive": null}}),
            &mut serve,
        );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("已排队") && l.text.contains("abc12345"))
    );

    // live target: shown within ~2s
    app.run_slash("/send abc123 再发一条", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"to": "abc12345-x", "targetLive": {"pid": 4242}}}),
            &mut serve,
        );
    assert!(app.lines.iter().any(|l| l.text.contains("消息已发给会话")));

    // a target without a message is a usage hint, nothing sent
    serve.sent.clear();
    app.run_slash("/send abc123", &mut serve);
    assert!(serve.sent.is_empty());
    assert!(app.lines.iter().any(|l| l.text.contains("用法：/send")));

    // bare /send: sessions are listed, the picker's pick prefills the command
    let mut serve = Serve::mock();
    let sessions = json!({"type": "result", "ok": true, "data": {"sessions": [
        {"id": "ffff0000", "topic": "另一个会话", "at": "2026-11-23T10:00:00Z", "current": false},
        {"id": "current123", "topic": "本会话", "at": "2026-11-23T10:00:00Z", "current": true}
    ]}});
    let mut app = App::new();
    app.run_slash("/send", &mut serve);
    assert!(
        serve.sent[0].contains("\"cmd\":\"sessions\"")
            || serve.sent[0].contains("\"cmd\": \"sessions\"")
    );
    let id: u64 = serde_json::from_str::<Value>(&serve.sent[0]).unwrap()["id"]
        .as_u64()
        .unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true, "data": sessions["data"].clone()}),
        &mut serve,
    );
    let picker = app.picker.as_ref().expect("target picker open");
    assert_eq!(picker.kind, PickerKind::SendTarget);
    assert!(
        picker.items.iter().all(|i| !i.current),
        "the current session is not a target"
    );
    app.picker.as_mut().unwrap().sel = 0;
    app.accept_picker(&mut serve);
    let typed: String = app.input.iter().collect();
    assert_eq!(typed, "/send ffff0000 ");
    assert_eq!(app.cursor, app.input.len());

    // history renders a received message in place
    let mut app = App::new();
    app.load_history(&json!({
        "items": [
            {"kind": "user", "text": "问点别的"},
            {"kind": "mail", "from": "ffff0000-1111-4222-8333-0123456789ab", "text": "测试跑完了"}
        ],
        "total": 2
    }));
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("✉ 来自会话 0123456789ab 的消息"))
    );
    assert!(app.lines.iter().any(|l| l.text.contains("测试跑完了")));
}

#[test]
fn handoff_with_id_sends_session_and_note_and_does_not_switch() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/share abc123 next: add tests", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "handoff");
    assert_eq!(sent["session"], "abc123");
    assert_eq!(sent["note"], "next: add tests");
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"target": "abc12345-x", "brief": "b"}}),
            &mut serve,
        );
    assert_eq!(app.respawn, None);
    assert!(app.lines.iter().any(|l| l.text.contains("abc12345")));
    assert!(
        !app.lines.iter().any(|l| l.text.contains("另一个窗口")),
        "closed target: no warning"
    );
}

#[test]
fn handoff_to_a_live_session_warns() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/handoff abc123", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {
                "target": "abc12345-x", "brief": "b", "queueId": "q1", "targetLive": {"pid": 4242}}}),
            &mut serve,
        );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("另一个窗口") && l.text.contains("4242"))
    );
}

#[test]
fn run_flag_and_autorun_command_reach_serve() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/send --run abc123 wake up", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(
        (
            sent["cmd"].as_str(),
            sent["run"].as_bool(),
            sent["text"].as_str()
        ),
        (Some("send"), Some(true), Some("wake up"))
    );
    app.run_slash("/share --run --full abc123", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(
        (
            sent["cmd"].as_str(),
            sent["run"].as_bool(),
            sent["full"].as_bool()
        ),
        (Some("handoff"), Some(true), Some(true))
    );
    app.run_slash("/send abc123 plain", &mut serve);
    assert!(
        serde_json::from_str::<Value>(&serve.sent[2])
            .unwrap()
            .get("run")
            .is_none(),
        "no flag, no wake"
    );
    app.run_slash("/autorun off", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[3]).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["policy"].as_str()),
        (Some("autorun"), Some("off"))
    );
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"policy": "off", "maxDepth": 2, "perHour": 6, "runsLastHour": 0, "queued": 0}}),
            &mut serve,
        );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("自动开工授权") && l.text.contains("off"))
    );
}

#[test]
fn orch_dispatches_to_the_standalone_commands_and_bare_picks_a_mode() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/orch share abc123 note here", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(
        (
            sent["cmd"].as_str(),
            sent["session"].as_str(),
            sent["note"].as_str()
        ),
        (Some("handoff"), Some("abc123"), Some("note here"))
    );
    app.run_slash("/orch share --full abc123", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["full"].as_bool()),
        (Some("handoff"), Some(true))
    );
    app.run_slash("/orch send abc123 hello there", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["text"].as_str()),
        (Some("send"), Some("hello there"))
    );
    app.run_slash("/orch takeover abc123", &mut serve);
    assert_eq!(
        serde_json::from_str::<Value>(&serve.sent[3]).unwrap()["cmd"],
        "takeover"
    );
    app.run_slash("/orch fork exp", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[4]).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["name"].as_str()),
        (Some("fork"), Some("exp"))
    );
    let before = serve.sent.len();
    app.run_slash("/orch bogus", &mut serve);
    assert_eq!(serve.sent.len(), before, "unknown sub sends nothing");
    assert!(app.lines.iter().any(|l| l.text.contains("用法：/orch")));
    // waiting rules follow the subcommand
    assert!(waits_for_turn("/orch", "share x"));
    assert!(!waits_for_turn("/orch", "share --full x"));
    assert!(!waits_for_turn("/orch", "send x y"));
    assert!(!waits_for_turn("/orch", ""));

    // bare /orch: the family picker; picking prefills the standalone command
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/orch", &mut serve);
    assert_eq!(app.picker.as_ref().expect("picker").kind, PickerKind::Orch);
    app.picker.as_mut().unwrap().sel = 1; // share --full
    app.accept_picker(&mut serve);
    assert_eq!(app.input.iter().collect::<String>(), "/share --full ");
    assert_eq!(app.cursor, app.input.len());
    assert!(serve.sent.is_empty(), "prefill only, nothing sent");

    // /orch + a partial subcommand + Tab: the picker opens on that mode
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.input = "/orch se".chars().collect();
    app.cursor = app.input.len();
    app.key(KeyCode::Tab.into(), &mut serve);
    let p = app.picker.as_ref().expect("picker");
    assert_eq!(p.kind, PickerKind::Orch);
    assert_eq!(p.items[p.sel].id, "send");
}

#[test]
fn handoff_full_copies_the_transcript_at_once_and_says_you_stay() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/share --full abc123 read the auth part", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "handoff");
    assert_eq!(sent["session"], "abc123");
    assert_eq!(sent["note"], "read the auth part");
    assert_eq!(sent["full"], true);
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"target": "abc12345-x", "full": true, "chars": 1234, "queueId": "q1"}}),
            &mut serve,
        );
    assert!(app.lines.iter().any(|l| l.text.contains("完整对话记录")
        && l.text.contains("1234")
        && l.text.contains("当前会话照常继续")));
    // a plain /handoff never carries the flag; --full needs no finished turn
    let mut serve = Serve::mock();
    app.run_slash("/handoff abc123", &mut serve);
    assert!(
        serde_json::from_str::<Value>(&serve.sent[0])
            .unwrap()
            .get("full")
            .is_none()
    );
    assert!(waits_for_turn("/share", "abc123"));
    assert!(!waits_for_turn("/share", "--full abc123"));
    assert!(waits_for_turn("/handoff", "abc123"), "old name still waits");

    // bare /handoff --full: the picked session gets the copy
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/share --full", &mut serve);
    let id = serde_json::from_str::<Value>(&serve.sent[0]).unwrap()["id"]
        .as_u64()
        .unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"sessions": [
                {"id": "ffff0000", "topic": "另一个会话", "at": "2026-11-23T10:00:00Z", "current": false}
            ]}}),
            &mut serve,
        );
    assert_eq!(
        app.picker.as_ref().expect("picker").kind,
        PickerKind::HandoffTarget
    );
    app.picker.as_mut().unwrap().sel = 0;
    app.accept_picker(&mut serve);
    assert_eq!(
        app.input.iter().collect::<String>(),
        "/share --full ffff0000 ",
        "pick prefills with the flags"
    );
    assert_eq!(serve.sent.len(), 1, "nothing sent until Enter");
    assert!(
        !app.transfer_full,
        "used up: the next picker pick is a plain handoff"
    );
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (
            sent["cmd"].as_str(),
            sent["session"].as_str(),
            sent["full"].as_bool()
        ),
        (Some("handoff"), Some("ffff0000"), Some(true))
    );

    // history: a received transcript is one folded line, its text behind it
    let mut app = App::new();
    app.load_history(&json!({
            "items": [{"kind": "handoff", "via": "copy", "from": "abcdef1234", "text": "user: a\nassistant: b"}],
            "total": 1
        }));
    let line = app
        .lines
        .iter()
        .find(|l| l.text.contains("完整对话记录"))
        .expect("folded line");
    assert!(line.text.contains("2 行"));
    assert_eq!(line.output.as_deref(), Some("user: a\nassistant: b"));
}

#[test]
fn handoff_list_and_cancel_send_their_own_commands() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/share list", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "handoff_list");
    let id = sent["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true, "data": {"handoffs": [
            {"queueId": "q1w2e3r4", "from": "aaaaaaaa-1", "target": "bbbbbbbb-2",
             "queuedAt": "2026-11-20T09:00:00Z", "expired": true, "preview": "## Goal\nship it"}
        ]}}),
        &mut serve,
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("q1w2e3r4") && l.text.contains("已过期"))
    );
    assert!(app.lines.iter().any(|l| l.text.contains("ship it")));

    app.run_slash("/share cancel q1w2", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent["cmd"], "handoff_cancel");
    assert_eq!(sent["queueId"], "q1w2");

    // bare cancel is a usage hint, not a command
    app.run_slash("/share cancel", &mut serve);
    assert_eq!(serve.sent.len(), 2);
}

#[test]
fn bare_takeover_opens_a_picker_without_the_current_session_and_sends_on_pick() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/takeover", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "sessions");
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"sessions": [
                {"id": "me-1", "createdAt": "2026-11-20T10:00", "messages": 4, "cwd": "/w", "name": "", "current": true},
                {"id": "other-2", "createdAt": "2026-11-20T09:00", "messages": 9, "cwd": "/w", "name": "", "current": false}
            ]}}),
            &mut serve,
        );
    let picker = app.picker.as_ref().expect("picker");
    assert_eq!(picker.kind, PickerKind::TakeoverSource);
    assert_eq!(picker.items.len(), 1);
    app.accept_picker(&mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "takeover");
    assert_eq!(sent["session"], "other-2");
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"from": "other-2", "brief": "## Goal\nTAKEN"}}),
            &mut serve,
        );
    assert_eq!(app.respawn, None);
    assert!(app.lines.iter().any(|l| l.text.contains("TAKEN")));
}

#[test]
fn sessions_picker_leads_with_topic() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/resume", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"sessions": [
                {"id": "abc12345-eeee", "createdAt": "2026-11-20T09:00", "ago": "3 小时前", "messages": 9,
                 "cwd": "/Users/lucas/tango", "name": "", "topic": "修复鼠标选区漂移的问题", "current": false},
                {"id": "fff67890-dddd", "createdAt": "2026-11-19T09:00", "messages": 0,
                 "cwd": "/tmp", "name": "", "topic": "", "current": false}
            ]}}),
            &mut serve,
        );
    let picker = app.picker.as_ref().expect("picker");
    let first = &picker.items[0];
    assert!(
        first.label.starts_with("修复鼠标选区漂移的问题"),
        "topic leads the label: {}",
        first.label
    );
    assert!(
        first.note.contains("tango"),
        "note carries cwd: {}",
        first.note
    );
    assert!(
        first.note.contains("9"),
        "note carries count: {}",
        first.note
    );
    assert!(
        first.note.contains("3 小时前"),
        "note carries relative time: {}",
        first.note
    );
    // a session with no first prompt falls back to the id, not an empty label;
    // without an ago field the note keeps the raw date
    let second = &picker.items[1];
    assert!(
        second.label.starts_with("fff67890"),
        "fallback keeps the id prefix: {}",
        second.label
    );
    assert!(
        second.note.contains("11-19"),
        "no ago field falls back to the raw date: {}",
        second.note
    );
}

#[test]
fn session_picker_renders_two_line_rows() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/Users/lucas/tango".into());
    app.run_slash("/resume", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"sessions": [
                {"id": "s-one", "createdAt": "2026-11-20T09:00", "ago": "3 小时前", "messages": 9,
                 "cwd": "/Users/lucas/tango", "name": "", "topic": "修复选区漂移", "current": false, "branch": "main"}
            ]}}),
            &mut serve,
        );
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    // the topic and its meta line render on DIFFERENT screen rows
    let line_of = |needle: &str| -> Option<usize> {
        (0..30).find(|&y| {
            let row: String = terminal.backend().buffer().content[y * 100..(y + 1) * 100]
                .iter()
                .map(|c| c.symbol().to_string())
                .collect();
            row.replace(' ', "").contains(needle)
        })
    };
    let topic_y = line_of("修复选区漂移").expect("topic on screen");
    let meta_y = line_of("条·").expect("meta line on screen");
    assert_ne!(
        topic_y, meta_y,
        "two-line layout: title and meta on separate rows"
    );
    assert!(meta_y > topic_y, "meta below the title");
}

#[test]
fn model_picker_shows_a_set_the_key_row_for_keyless_sources() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/model", &mut serve);
    let id = serde_json::from_str::<Value>(&serve.sent[0]).unwrap()["id"]
        .as_u64()
        .unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"current": "mock/mock", "models": [
                {"id": "mock/mock", "keyed": true, "contextWindow": 200000, "platform": "mock", "region": null, "efforts": []}
            ], "gateways": [
                {"id": "hub-tknet", "label": "hub-tknet", "keyEnv": "HUB_TKNET_API_KEY", "hasKey": false, "count": 0}
            ]}}),
            &mut serve,
        );
    let p = app.picker.as_ref().expect("picker");
    let hint = p.items.iter().find(|i| i.id.is_empty()).expect("hint row");
    assert!(hint.label.contains("HUB_TKNET_API_KEY"));
    assert_eq!(hint.group, "hub-tknet");
    let before = serve.sent.len();
    app.picker.as_mut().unwrap().sel = p.items.iter().position(|i| i.id.is_empty()).unwrap();
    app.accept_picker(&mut serve);
    assert_eq!(serve.sent.len(), before, "a hint row is not a model");
}

#[test]
fn share_and_send_pick_live_windows_while_resume_lists_history() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/share", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["live"].as_bool()),
        (Some("sessions"), Some(true))
    );
    app.run_slash("/send", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent["live"], true);
    app.run_slash("/resume", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    assert!(sent.get("live").is_none(), "resume keeps the full history");
}

#[test]
fn session_rows_carry_id_and_kind_so_repeats_are_tellable_apart() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/resume", &mut serve);
    let id = serde_json::from_str::<Value>(&serve.sent[0]).unwrap()["id"]
        .as_u64()
        .unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"sessions": [
                {"id": "427f7386-2f24-4923-93f7-0ad2040a8182", "createdAt": "2026-12-02T09:00", "ago": "1 分钟前", "messages": 6,
                 "cwd": "/Users/lucas/tango", "name": "", "topic": "[scheduled task \"晨间摘要\"] 总结 ~/tango 仓库昨日改动，三行以内", "current": false, "branch": "main"}
            ]}}),
            &mut serve,
        );
    let p = app.picker.as_ref().expect("picker");
    assert_eq!(
        p.items[0].label, "总结 ~/tango 仓库昨日改动，三行以内",
        "the task prefix is not part of the title"
    );
    assert!(
        p.items[0].note.contains("0ad2040a8182"),
        "the id matches the target window's status bar: {}",
        p.items[0].note
    );
    assert!(
        p.items[0].note.contains("定时 晨间摘要"),
        "kind names the scheduled task: {}",
        p.items[0].note
    );
}

#[test]
fn session_manager_picker_requests_a_page_and_filters_server_side() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    app.run_slash("/resume", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "sessions");
    assert_eq!(sent["limit"], 200);
    assert_eq!(sent["sort"], "activity");
    assert_eq!(sent["cwdFilter"], "/w", "the panel starts project-scoped");
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"total": 300, "sessions": [
                {"id": "aaaa0000-0000-4000-8000-000000000001", "createdAt": "2026-12-01T09:00",
                 "ago": "1 天前", "messages": 4, "cwd": "/w", "name": "", "topic": "一件旧事",
                 "current": false, "branch": "main", "idleDays": 12.3, "pinned": true, "live": false,
                 "archived": false, "tags": ["tknet"], "costKnown": true, "costUsd": 1.25, "hasGoal": false}
            ]}}),
            &mut serve,
        );
    let p = app.picker.as_ref().unwrap();
    assert_eq!(p.session_total, 300);
    assert!(
        p.items[0].label.starts_with("★ "),
        "pinned badge: {}",
        p.items[0].label
    );
    assert!(p.items[0].note.contains("闲置 12d"), "{}", p.items[0].note);
    assert!(p.items[0].note.contains("$1.25"), "{}", p.items[0].note);
    assert!(p.items[0].note.contains("#tknet"), "{}", p.items[0].note);

    // ctrl+l cycles the idle threshold and re-requests with idleDays
    ctrl_key(&mut app, 'l', &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "sessions");
    assert_eq!(sent["idleDays"], 1.0);
    assert_eq!(app.picker.as_ref().unwrap().session_idle, Some(1));
    // ctrl+f toggles the state filter
    ctrl_key(&mut app, 'f', &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["state"], "live");
    // ctrl+s cycles the sort
    ctrl_key(&mut app, 's', &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["sort"], "created");
    // ctrl+a shows all projects: no cwdFilter on the next request
    ctrl_key(&mut app, 'a', &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert!(sent.get("cwdFilter").is_none());
}

#[test]
fn session_manager_pages_more_when_reaching_the_end() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    manager_picker(
        &mut serve,
        &mut app,
        json!({"total": 2, "sessions": [
            {"id": "s-1", "createdAt": "x", "messages": 1, "cwd": "/w", "name": "",
             "topic": "第一条", "current": false, "branch": ""}
        ]}),
    );
    // reaching the end of the loaded rows asks for the next page
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "sessions");
    assert_eq!(sent["offset"], 1);
    let id = sent["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true, "data": {"total": 2, "sessions": [
            {"id": "s-2", "createdAt": "x", "messages": 1, "cwd": "/w", "name": "",
             "topic": "第二条", "current": false, "branch": ""}
        ]}}),
        &mut serve,
    );
    let p = app.picker.as_ref().unwrap();
    assert_eq!(p.items.len(), 2, "the next page is appended");
    assert_eq!(p.items[1].label, "第二条");
}

#[test]
fn session_manager_detail_trash_and_armed_purge() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.nvim_preference = "builtin".into();
    manager_picker(
        &mut serve,
        &mut app,
        json!({"total": 1, "sessions": [
            {"id": "trash-1", "createdAt": "x", "messages": 3, "cwd": "/w", "name": "old",
             "topic": "x", "current": false, "branch": "", "idleDays": 9.0,
             "pinned": false, "archived": false, "tags": []}
        ]}),
    );
    // ctrl+v: detail goes to the viewer
    ctrl_key(&mut app, 'v', &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "session_detail");
    assert_eq!(sent["session"], "trash-1");
    let id = sent["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true, "data": {"session": {
            "id": "trash-1", "name": "old", "cwd": "/w", "branch": "main", "messages": 3,
            "tokens": {"input": 1000, "output": 200, "cacheRead": 0, "cacheWrite": 0},
            "costKnown": true, "costUsd": 0.5, "snapshots": 2, "tags": [], "pinned": false,
            "archived": false, "live": false, "hasGoal": false, "path": "/w/sessions/trash-1.jsonl"
        }}}),
        &mut serve,
    );
    let v = app.viewer.as_ref().expect("detail viewer");
    assert!(v.read_only);
    assert!(
        v.text.contains("trash-1") && v.text.contains("$0.5000") && v.text.contains("2"),
        "detail text: {}",
        v.text
    );

    // close the viewer (Esc), back in the picker
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut serve,
    );
    // ctrl+x: to the recycle bin
    ctrl_key(&mut app, 'x', &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "session_trash");
    assert_eq!(sent["sessions"], json!(["trash-1"]));
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"op": "trash", "moved": 1, "bytes": 10}}),
            &mut serve,
        );
    let new_sessions: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(new_sessions["cmd"], "sessions", "an op refreshes the list");
    let id2 = new_sessions["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id2, "ok": true, "data": {"total": 1, "sessions": [
            {"id": "trash-1", "createdAt": "x", "messages": 3, "cwd": "/w", "name": "old",
             "topic": "x", "current": false, "branch": ""}
        ]}}),
        &mut serve,
    );
    // ctrl+e arms; a second ctrl+e permanently deletes
    ctrl_key(&mut app, 'e', &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        sent["cmd"], "sessions",
        "first ctrl+e only arms (no purge sent yet)"
    );
    assert!(app.lines.last().unwrap().text.contains("ctrl+e"));
    ctrl_key(&mut app, 'e', &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "session_purge");
    assert_eq!(sent["sessions"], json!(["trash-1"]));
    assert_eq!(sent["fromTrash"], false);
}

#[test]
fn session_manager_ctrl_t_edits_tags() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    manager_picker(
        &mut serve,
        &mut app,
        json!({"total": 1, "sessions": [
            {"id": "tag-1", "createdAt": "x", "messages": 1, "cwd": "/w", "name": "",
             "topic": "x", "current": false, "branch": "", "tags": ["tknet"]}
        ]}),
    );
    // ctrl+t starts editing with the current tags in the query
    ctrl_key(&mut app, 't', &mut serve);
    assert_eq!(
        app.picker.as_ref().unwrap().tagging.as_deref(),
        Some("tag-1")
    );
    assert_eq!(app.picker.as_ref().unwrap().query, "tknet");
    // type more tags and commit with Enter
    for c in " old,api".chars() {
        app.key(
            crossterm::event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            &mut serve,
        );
    }
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "session_tags");
    assert_eq!(sent["session"], "tag-1");
    assert_eq!(sent["tags"], json!(["tknet", "old", "api"]));
    assert!(app.picker.is_none(), "the picker closes after saving tags");
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"session": "tag-1", "tags": ["tknet", "old", "api"]}}),
            &mut serve,
        );
    assert!(
        app.lines.last().unwrap().text.contains("tknet"),
        "a toast names the tags"
    );
    let refresh: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        refresh["cmd"], "sessions",
        "the list refreshes after saving"
    );

    // Esc cancels editing without sending anything
    manager_picker(
        &mut serve,
        &mut app,
        json!({"total": 1, "sessions": [
            {"id": "tag-2", "createdAt": "x", "messages": 1, "cwd": "/w", "name": "",
             "topic": "x", "current": false, "branch": "", "tags": ["a"]}
        ]}),
    );
    ctrl_key(&mut app, 't', &mut serve);
    let before = serve.sent.len();
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut serve,
    );
    assert_eq!(serve.sent.len(), before, "Esc sends nothing");
    assert!(app.picker.is_some(), "Esc leaves the picker open");
    assert!(app.picker.as_ref().unwrap().tagging.is_none());
    assert_eq!(app.picker.as_ref().unwrap().query, "");
}

#[test]
fn session_manager_panel_is_eighty_percent_of_the_screen() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let rows: Vec<Value> = (0..60)
        .map(|i| {
            json!({"id": format!("s-{i}"), "createdAt": "2026-12-01T09:00", "messages": 1,
                       "cwd": "/w", "name": "", "topic": format!("topic {i}"), "current": false,
                       "branch": ""})
        })
        .collect();
    manager_picker(&mut serve, &mut app, json!({"total": 60, "sessions": rows}));
    let (window, query, pag, hint, total) = app.picker_metrics(100, 40).unwrap();
    assert_eq!(total, 32, "80% of 40 rows");
    assert_eq!(query, 1);
    assert_eq!(
        pag, 1,
        "the counter row is budgeted when the list overflows"
    );
    assert_eq!(hint, 2);
    assert_eq!(
        window, 14,
        "two-line rows: 14 items in the remaining 28 rows"
    );
    // the other managers stay compact (half the screen at most)
    app.open_hygiene_picker(&[], 14, false);
    let (_, _, _, _, ht) = app.picker_metrics(100, 40).unwrap();
    assert!(ht <= 20, "hygiene stays at most half: {ht}");
    // a 24-row terminal draws the tall list without panicking
    manager_picker(
        &mut serve,
        &mut app,
        json!({"total": 60, "sessions": (0..60)
            .map(|i| json!({"id": format!("s-{i}"), "createdAt": "x", "messages": 1, "cwd": "/w",
                            "name": "", "topic": format!("topic {i}"), "current": false, "branch": ""}))
            .collect::<Vec<_>>()}),
    );
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let screen: String = (0..24)
        .map(|y| {
            (0..100)
                .map(|x| term.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        screen.contains("topic 0"),
        "the rows are on screen at 24 rows"
    );
    assert!(screen.contains("1–"), "the counter row shows");
}

#[test]
fn session_preview_and_detail_use_the_builtin_viewer_not_nvim() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.nvim_preference = "readonly".into(); // nvim configured for other viewers
    manager_picker(
        &mut serve,
        &mut app,
        json!({"total": 1, "sessions": [
            {"id": "pv-1", "createdAt": "x", "messages": 2, "cwd": "/w", "name": "",
             "topic": "看一眼", "current": false, "branch": ""}
        ]}),
    );
    // space: preview goes straight to the built-in viewer
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "session_preview");
    let pid = sent["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": pid, "ok": true, "data": {"preview": "❯ 看一眼\n• 好的"}}),
        &mut serve,
    );
    assert!(app.viewer.as_ref().is_some_and(|v| v.read_only));
    assert!(
        app.pending_viewer.is_none(),
        "no nvim ask dialog was queued"
    );
    assert_eq!(
        app.picker.as_ref().map(|p| p.kind),
        Some(PickerKind::Session)
    );
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut serve,
    );

    // ctrl+v: detail goes straight to the built-in viewer too
    ctrl_key(&mut app, 'v', &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "session_detail");
    let did = sent["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": did, "ok": true, "data": {"session": {
            "id": "pv-1", "name": "n", "cwd": "/w", "branch": "main", "messages": 2,
            "tokens": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0},
            "costKnown": true, "costUsd": 0.0, "snapshots": 0, "tags": [], "pinned": false,
            "archived": false, "live": false, "hasGoal": false, "path": "/w/pv-1.jsonl"
        }}}),
        &mut serve,
    );
    assert!(
        app.viewer
            .as_ref()
            .is_some_and(|v| v.read_only && v.text.contains("pv-1"))
    );
    assert!(app.pending_viewer.is_none());
}

#[test]
fn storage_panel_lists_buckets_and_cleans_the_picked_one() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/storage", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "cleanup_plan");
    let id = sent["id"].as_u64().unwrap();
    let plan = |empty: u64, snap: u64| {
        json!({"type": "result", "id": id, "ok": true, "data": {
            "categories": [
                {"id": "empty", "count": empty, "bytes": 2000, "items": []},
                {"id": "trash", "count": 0, "bytes": 0, "items": []},
                {"id": "snapshots", "count": snap, "bytes": 5_000_000, "items": []},
                {"id": "locks", "count": 0, "bytes": 0, "items": []},
                {"id": "goals", "count": 0, "bytes": 0, "items": []}
            ], "count": empty + snap, "bytes": 2000 + 5_000_000,
            "trashRetentionDays": 30
        }})
    };
    app.frame(plan(0, 2), &mut serve);
    let p = app.picker.as_ref().expect("storage picker");
    assert_eq!(p.kind, PickerKind::Storage);
    let ids: Vec<&str> = p.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "cat:empty",
            "cat:trash",
            "cat:snapshots",
            "cat:locks",
            "cat:goals",
            "run:all",
            "refresh"
        ]
    );
    let snap = p.items.iter().find(|i| i.id == "cat:snapshots").unwrap();
    assert!(snap.label.contains('2'), "{}", snap.label);
    assert!(snap.note.contains("5.0 MB"), "{}", snap.note);
    let empty = p.items.iter().find(|i| i.id == "cat:empty").unwrap();
    assert!(empty.warn, "an empty bucket is a muted row");
    let all = p.items.iter().find(|i| i.id == "run:all").unwrap();
    assert!(all.label.contains('2'), "{}", all.label);
    assert!(all.label.contains("5.0 MB"), "{}", all.label);

    // Enter on a bucket with nothing to clean sends nothing
    app.picker.as_mut().unwrap().sel = 0;
    let before = serve.sent.len();
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    assert_eq!(serve.sent.len(), before, "an empty bucket is a no-op");

    // pick the plan again and clean just the snapshots bucket
    app.run_slash("/storage", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    let id2 = sent["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id2, "ok": true, "data": {
            "categories": [
                {"id": "empty", "count": 0, "bytes": 0, "items": []},
                {"id": "trash", "count": 0, "bytes": 0, "items": []},
                {"id": "snapshots", "count": 2, "bytes": 5_000_000, "items": []},
                {"id": "locks", "count": 0, "bytes": 0, "items": []},
                {"id": "goals", "count": 0, "bytes": 0, "items": []}
            ], "count": 2, "bytes": 5_000_000, "trashRetentionDays": 30
        }}),
        &mut serve,
    );
    app.picker.as_mut().unwrap().sel = 2; // cat:snapshots
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    let run: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(run["cmd"], "cleanup_run");
    assert_eq!(run["categories"], json!(["snapshots"]));
    let rid = run["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": rid, "ok": true, "data": {
                "removed": {"snapshots": {"count": 2, "bytes": 5_000_000}}, "count": 2, "bytes": 5_000_000
            }}),
            &mut serve,
        );
    assert!(
        app.lines.last().unwrap().text.contains("2"),
        "a toast reports the count"
    );
    let refresh: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        refresh["cmd"], "cleanup_plan",
        "the plan is fetched again after cleaning"
    );

    // and Enter on run:all asks for every bucket
    let id3 = refresh["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id3, "ok": true, "data": {
            "categories": [
                {"id": "empty", "count": 1, "bytes": 100, "items": []},
                {"id": "trash", "count": 0, "bytes": 0, "items": []},
                {"id": "snapshots", "count": 0, "bytes": 0, "items": []},
                {"id": "locks", "count": 0, "bytes": 0, "items": []},
                {"id": "goals", "count": 0, "bytes": 0, "items": []}
            ], "count": 1, "bytes": 100, "trashRetentionDays": 30
        }}),
        &mut serve,
    );
    let all_idx = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|i| i.id == "run:all")
        .unwrap();
    app.picker.as_mut().unwrap().sel = all_idx;
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    let run: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(run["cmd"], "cleanup_run");
    assert_eq!(run["categories"], json!(["all"]));
}

#[test]
fn session_manager_bulk_arms_then_confirms() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    manager_picker(
        &mut serve,
        &mut app,
        json!({"total": 1, "sessions": [
            {"id": "bulk-1", "createdAt": "x", "messages": 1, "cwd": "/w", "name": "",
             "topic": "x", "current": false, "branch": "", "idleDays": 30.0}
        ]}),
    );
    // set an idle threshold so the bulk request carries it
    ctrl_key(&mut app, 'l', &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    let id = sent["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true, "data": {"total": 1, "sessions": [
            {"id": "bulk-1", "createdAt": "x", "messages": 1, "cwd": "/w", "name": "",
             "topic": "x", "current": false, "branch": "", "idleDays": 30.0}
        ]}}),
        &mut serve,
    );
    // first ctrl+g: dry run
    ctrl_key(&mut app, 'g', &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "sessions_bulk");
    assert_eq!(sent["idleDays"], 1.0);
    assert_eq!(sent["action"], "trash");
    assert_eq!(sent["dryRun"], true);
    let id = sent["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true, "data": {
            "action": "trash", "matched": 4, "selected": 3, "bytes": 270_000_000u64,
            "excluded": [{"reason": "pinned", "count": 1}], "dryRun": true, "sample": ["bulk-1"]
        }}),
        &mut serve,
    );
    assert!(app.picker.as_ref().unwrap().bulk_armed);
    assert!(app.lines.last().unwrap().text.contains("3"));
    // second ctrl+g: confirmed
    ctrl_key(&mut app, 'g', &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "sessions_bulk");
    assert_eq!(sent["dryRun"], false);
}

#[test]
fn session_picker_space_previews_in_viewer() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.nvim_preference = "builtin".into(); // previews open the built-in viewer
    app.serve_cwd = Some("/w".into());
    app.run_slash("/resume", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let id = sent["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true, "data": {"sessions": [
            {"id": "prev-1", "createdAt": "x", "messages": 2, "cwd": "/w", "name": "",
             "topic": "看看预览", "current": false, "branch": ""}
        ]}}),
        &mut serve,
    );
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent["cmd"], "session_preview");
    assert_eq!(sent["session"], "prev-1");
    let cmd_id = sent["id"].as_u64().unwrap();
    // serve replies with the digest → the read-only viewer shows it
    app.frame(
        json!({"type": "result", "id": cmd_id, "ok": true,
                   "data": {"preview": "❯ 看看预览\n• 好的，这是回复"}}),
        &mut serve,
    );
    let v = app.viewer.as_ref().expect("preview viewer opened");
    assert!(v.read_only);
    assert!(v.text.contains("看看预览"));
}

#[test]
fn footer_mode_and_model_buttons_are_clickable() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.mode = "auto".into();
    app.model = "zhipu-plan/glm-5.4".into();
    app.serve_cwd = Some("/work/x".into());
    let mut term = Terminal::new(TestBackend::new(80, 40)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let (m, p) = (app.mode_area, app.model_area);
    assert!(m.width > 0 && p.width > 0, "both buttons have a rect");
    assert_eq!(
        m.y,
        app.input_area.y + app.input_area.height,
        "they sit on the footer, not in the input box"
    );
    let b = term.backend().buffer();
    let at = |r: Rect| {
        (r.x..r.x + r.width)
            .map(|x| b[(x, r.y)].symbol())
            .collect::<String>()
    };
    assert_eq!(at(m), "auto");
    assert!(at(p).contains("glm-5.4"), "model button: {}", at(p));
    let click = |app: &mut App, serve: &mut Serve, r: Rect| {
        app.handle(
            Event::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: r.x + 1,
                row: r.y,
                modifiers: KeyModifiers::NONE,
            }),
            serve,
        );
    };
    // the level is its own button, shown without the word "effort"
    app.effort = "medium".into();
    term.draw(|f| app.draw(f)).unwrap();
    let e = app.effort_area;
    assert!(e.width > 0, "level button has a rect");
    let b = term.backend().buffer();
    let at_e: String = (e.x..e.x + e.width).map(|x| b[(x, e.y)].symbol()).collect();
    assert_eq!(at_e, "medium");
    let whole: String = (0..80).map(|x| b[(x, e.y)].symbol()).collect();
    assert!(
        !whole.contains("effort"),
        "no `effort` word on screen: {whole}"
    );
    click(&mut app, &mut serve, e);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        sent["cmd"], "status",
        "the level button opens the effort picker"
    );
    // adding the level button shifts the footer: re-read the rects
    let (m, p) = (app.mode_area, app.model_area);
    // the model button asks serve for the model list (the picker opens on the answer)
    click(&mut app, &mut serve, p);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "models");
    // the mode button → the mode picker on the current mode (the key cycles; a click asks)
    click(&mut app, &mut serve, m);
    let picker = app
        .picker
        .as_ref()
        .expect("a click on the button opens the picker");
    assert_eq!(picker.kind, PickerKind::Mode);
    assert_eq!(
        picker.items[picker.sel].id, "auto",
        "the current mode is selected"
    );
    // a second click closes it
    click(&mut app, &mut serve, m);
    assert!(app.picker.is_none());
}

#[test]
fn footer_names_the_working_model_and_its_group() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({
            "type": "hello", "sessionId": "12345678", "mode": "ask",
            "model": "ruaara/qwen4-35b-a3b",
            "modelHome": "ruaara/qwen4-35b-a3b",
            "modelGroup": "fast"
        }),
        &mut serve,
    );
    let mut term = Terminal::new(TestBackend::new(100, 40)).unwrap();
    let button = |app: &App, term: &Terminal<TestBackend>| {
        let p = app.model_area;
        let b = term.backend().buffer();
        (p.x..p.x + p.width)
            .map(|x| b[(x, p.y)].symbol())
            .collect::<String>()
    };
    term.draw(|f| app.draw(f)).unwrap();
    let at = button(&app, &term);
    assert!(
        at.contains("qwen4-35b-a3b") && at.contains("fast") && !at.contains('↯'),
        "{at}"
    );

    app.frame(
        json!({"type": "notice", "text": "↯ switched", "model": "kimi-code/kimi-for-coding"}),
        &mut serve,
    );
    term.draw(|f| app.draw(f)).unwrap();
    let at = button(&app, &term);
    assert!(
        at.contains('↯') && at.contains("kimi-for-coding") && at.contains("fast"),
        "{at}"
    );

    app.frame(
        json!({"type": "turn_end", "model": "ruaara/qwen4-35b-a3b"}),
        &mut serve,
    );
    term.draw(|f| app.draw(f)).unwrap();
    let at = button(&app, &term);
    assert!(at.contains("qwen4-35b-a3b") && !at.contains('↯'), "{at}");

    app.frame(
        json!({"type": "notice", "text": "↯ switched", "model": "kimi-code/kimi-for-coding"}),
        &mut serve,
    );
    app.frame(
        json!({"type": "turn_end", "model": "kimi-code/kimi-for-coding"}),
        &mut serve,
    );
    app.model_flash_until = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
    term.draw(|f| app.draw(f)).unwrap();
    let at = button(&app, &term);
    assert!(
        at.contains("kimi-for-coding") && at.contains("fast") && !at.contains('↯'),
        "{at}"
    );
    let p = app.model_area;
    let fg = term.backend().buffer()[(p.x, p.y)].fg;
    assert_ne!(
        fg,
        ratatui::style::Color::Reset,
        "a fallback stays warning-colored"
    );
}

#[test]
fn short_session_is_the_uuid_tail() {
    assert_eq!(
        short_session("427f7386-2f24-4923-93f7-0ad2040a8182"),
        "0ad2040a8182"
    );
    assert_eq!(short_session("a1b2c3d4e5f67890"), "a1b2c3d4e5f67890");
    assert_eq!(
        short_session("task-晨间摘要-2026-11-23-13-32-04"),
        "task-晨间摘要-2026-11-23-13-32-04"
    );
}

#[test]
fn resume_with_an_id_resolves_before_switching() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // no match: an error line, the current serve stays (no respawn)
    app.run_slash("/resume /resume 427f7386", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "session_resolve");
    assert_eq!(sent["session"], "/resume 427f7386");
    assert_eq!(app.respawn, None, "nothing torn down before serve answers");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": false,
                   "error": "no session matches \"/resume 427f7386\" (tango --sessions)"}),
        &mut serve,
    );
    assert_eq!(app.respawn, None);
    let last = app.lines.last().unwrap();
    assert_eq!(last.tone, Tone::Error);
    assert!(last.text.contains("no session matches"), "{}", last.text);
    assert!(last.text.contains("当前会话不变"), "{}", last.text);
    // ambiguous prefix: same, an error and no switch
    app.run_slash("/resume 4", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": false,
                   "error": "ambiguous \"4\": 427f7386, 4a1b2c3d"}),
        &mut serve,
    );
    assert_eq!(app.respawn, None);
    assert!(app.lines.last().unwrap().text.contains("ambiguous"));
    // unique hit: switch to the full id serve resolved
    app.run_slash("/resume 427f", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
                   "data": {"id": "427f7386-2f24-4923-93f7-0ad2040a8182"}}),
        &mut serve,
    );
    assert_eq!(
        app.respawn,
        Some(Some("427f7386-2f24-4923-93f7-0ad2040a8182".into()))
    );
}

#[test]
fn session_picker_ctrl_r_renames() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    app.run_slash("/resume", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let id = sent["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true, "data": {"sessions": [
            {"id": "ren-1", "createdAt": "x", "messages": 2, "cwd": "/w", "name": "",
             "topic": "待重命名", "current": false, "branch": ""}
        ]}}),
        &mut serve,
    );
    // ctrl+r enters rename mode; typing edits the name; enter commits
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
        &mut serve,
    );
    for c in "新名字".chars() {
        app.key(
            crossterm::event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            &mut serve,
        );
    }
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent["cmd"], "session_rename");
    assert_eq!(sent["session"], "ren-1");
    assert_eq!(sent["name"], "新名字");
    assert!(app.picker.is_none(), "picker closes after renaming");
}

#[test]
fn session_manager_search_line_names_the_scope_directory_and_branch() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/proj-a".into());
    app.serve_branch = "main".into();
    app.run_slash("/resume", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let id = sent["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true, "data": {"total": 1, "sessions": [
            {"id": "a-main", "createdAt": "1", "messages": 1, "cwd": "/proj-a", "name": "",
             "topic": "A主分支", "current": false, "branch": "main"}
        ]}}),
        &mut serve,
    );
    // the picker's top row: the search line with its scope chips
    let search_line = |app: &mut App| -> String {
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .find(|r| r.contains("搜") || r.contains("Search"))
            // wide CJK cells pad their second column: join without spaces to compare
            .map(|r| r.chars().filter(|c| !c.is_whitespace()).collect::<String>())
            .unwrap_or_default()
    };
    let row = search_line(&mut app);
    // the default scope names the exact directory, not a vague "this project"
    assert!(
        row.contains("目录/proj-a") || row.contains("dir/proj-a"),
        "directory chip: {row}"
    );
    assert!(!row.contains("分支"), "no branch chip before ctrl+b: {row}");
    // ctrl+b adds the branch, and names it
    ctrl_key(&mut app, 'b', &mut serve);
    let row = search_line(&mut app);
    assert!(
        row.contains("分支main") || row.contains("branchmain"),
        "branch chip: {row}"
    );
    // ctrl+a lifts the directory filter and says so
    ctrl_key(&mut app, 'a', &mut serve);
    let row = search_line(&mut app);
    assert!(
        row.contains("所有项目") || row.contains("allprojects"),
        "all-projects chip: {row}"
    );
    assert!(
        !row.contains("/proj-a"),
        "no directory chip when lifted: {row}"
    );
}

#[test]
fn tilde_home_shortens_only_the_home_prefix() {
    let home = home_dir().unwrap();
    assert_eq!(tilde_home(&format!("{home}/proj/a")), "~/proj/a");
    assert_eq!(tilde_home(&home), home, "home itself stays a real path");
    assert_eq!(tilde_home("/elsewhere/x"), "/elsewhere/x");
}

#[test]
fn session_picker_project_and_branch_filters() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/proj-a".into());
    app.serve_branch = "main".into();
    app.run_slash("/resume", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let id = sent["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true, "data": {"sessions": [
            {"id": "a-main", "createdAt": "1", "messages": 1, "cwd": "/proj-a", "name": "",
             "topic": "A主分支", "current": false, "branch": "main"},
            {"id": "a-dev", "createdAt": "2", "messages": 1, "cwd": "/proj-a", "name": "",
             "topic": "A开发分支", "current": false, "branch": "dev"},
            {"id": "b-one", "createdAt": "3", "messages": 1, "cwd": "/proj-b", "name": "",
             "topic": "B项目", "current": false, "branch": "main"}
        ]}}),
        &mut serve,
    );
    let visible = |app: &App| -> Vec<String> {
        app.picker
            .as_ref()
            .unwrap()
            .filtered_items()
            .iter()
            .map(|i| i.id.clone())
            .collect()
    };
    // default: this project only
    assert_eq!(visible(&app), vec!["a-main", "a-dev"]);
    // ctrl+b: only sessions on this branch
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
        &mut serve,
    );
    assert_eq!(visible(&app), vec!["a-main"]);
    // ctrl+b again: back to project scope
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
        &mut serve,
    );
    assert_eq!(visible(&app), vec!["a-main", "a-dev"]);
    // ctrl+a: every project
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
        &mut serve,
    );
    assert_eq!(visible(&app), vec!["a-main", "a-dev", "b-one"]);
}
