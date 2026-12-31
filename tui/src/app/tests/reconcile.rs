use super::*;

#[test]
fn bg_auto_reconcile_live_batch_once() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.prompt_sent = true;
    app.background_user_prompted = true;
    live_finish(&mut app, &mut serve, "process:quiet", false);
    app.handle(Event::Tick, &mut serve);
    assert!(serve.sent.is_empty());
    live_finish(&mut app, &mut serve, "process:a", true);
    live_finish(&mut app, &mut serve, "process:b", true);
    app.handle(Event::Tick, &mut serve);
    app.handle(Event::Tick, &mut serve);
    assert_eq!(serve.sent.len(), 1);
    let cmd: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(cmd["cmd"], "background_reconcile");
    assert_eq!(cmd["uids"], json!(["process:a", "process:b"]));
}

#[test]
fn bg_prediction_does_not_block_idle_completion_or_report_success_for_failure() {
    let mut app = bg_armed_app();
    let mut serve = Serve::mock();
    app.show_predictions(vec!["What happened to the build?".into()]);
    assert!(app.choices.as_ref().is_some_and(|c| c.predicted));
    for (event, status) in [("started", "running"), ("finished", "failed")] {
        let mut item = bg_item("process:build", "p8", "process", "cargo build", "/w", status);
        item["onComplete"] = json!("continue");
        app.frame(json!({"type":"background","event":event,"item":item,"pendingReconcile":true}), &mut serve);
    }
    live_finish(&mut app, &mut serve, "process:a", true);
    app.handle(Event::Tick, &mut serve);
    assert_eq!(bg_reconcile_count(&serve), 1);
    assert!(app.choices.is_none());
    let id = app.background_reconcile_id.unwrap();
    app.frame(json!({"type":"result","id":id,"ok":true,"data":{
        "started":true,"batch":["process:a","process:build"],"completed":true
    }}), &mut serve);
    let line = &app.lines[app.background_reconcile_line.unwrap()];
    assert!(line.text.contains("p8") && (line.text.contains("失败") || line.text.contains("failed")), "{}", line.text);
    assert!(!line.text.starts_with('✓'));
    app.handle(Event::Tick, &mut serve);
    assert_eq!(bg_reconcile_count(&serve), 1);
}

#[test]
fn bg_auto_reconcile_waits_for_safe_input() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.submit_text(&mut serve, "run tests".into(), vec![]);
    serve.sent.clear();
    live_finish(&mut app, &mut serve, "process:x", true);
    app.handle(Event::Tick, &mut serve);
    app.busy = false;
    app.input = "draft".chars().collect();
    app.handle(Event::Tick, &mut serve);
    app.input.clear();
    app.background_manage = true;
    app.handle(Event::Tick, &mut serve);
    assert!(serve.sent.is_empty());
    app.background_manage = false;
    app.handle(Event::Tick, &mut serve);
    assert_eq!(serve.sent.len(), 1);
}

#[test]
fn bg_auto_reconcile_waits_for_outcome_and_finishes_once() {
    let mut serve = Serve::mock();
    let mut app = bg_armed_app();
    live_finish(&mut app, &mut serve, "process:a", true);
    app.handle(Event::Tick, &mut serve);
    let sent: Value = serve
        .sent
        .iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .find(|v| v["cmd"] == "background_reconcile")
        .unwrap();
    assert_eq!(sent["uids"], json!(["process:a"]));
    assert_eq!(sent["waitForOutcome"], json!(true));
    assert!(app.busy, "the automatic turn is visibly in progress");
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("正在处理") || l.text.contains("Processing")),
        "a visible status line starts the work"
    );
    // the model's no-op answer is not printed as a stray transcript line
    app.frame(
        json!({"type":"stream","event":{"type":"text","delta":"…"}}),
        &mut serve,
    );
    app.frame(
            json!({"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"…"}]}}),
            &mut serve,
        );
    assert!(
        !app.lines.iter().any(|l| l.text.trim() == "…"),
        "the ellipsis-only reply is suppressed"
    );
    app.frame(
        json!({"type":"result","id":sent["id"],"ok":true,"data":{
            "started":true,"batch":["process:a"],"completed":true
        }}),
        &mut serve,
    );
    assert!(!app.busy, "the automatic turn released busy");
    assert!(app.background_reconcile_pending.is_empty());
    assert!(app.background_reconcile_inflight.is_empty());
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("后台结果已处理")
                || l.text.contains("Background results handled")),
        "the completion is readable in chat: {:?}",
        app.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    app.handle(Event::Tick, &mut serve);
    app.handle(Event::Tick, &mut serve);
    assert_eq!(
        bg_reconcile_count(&serve),
        1,
        "completed once, never repeated"
    );
}

#[test]
fn bg_auto_reconcile_decline_keeps_batch_and_retries_after_backoff() {
    let mut serve = Serve::mock();
    let mut app = bg_armed_app();
    live_finish(&mut app, &mut serve, "process:b", true);
    app.handle(Event::Tick, &mut serve);
    let first: Value = serve
        .sent
        .iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .find(|v| v["cmd"] == "background_reconcile")
        .unwrap();
    app.frame(
        json!({"type":"result","id":first["id"],"ok":true,"data":{
            "started":false,"reason":"busy"
        }}),
        &mut serve,
    );
    assert!(!app.busy);
    assert!(app.background_reconcile_pending.contains("process:b"));
    assert!(app.background_retry.is_some(), "a backoff is armed");
    app.handle(Event::Tick, &mut serve);
    assert_eq!(
        bg_reconcile_count(&serve),
        1,
        "no hot retry before the backoff"
    );
    app.background_retry = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
    app.handle(Event::Tick, &mut serve);
    assert_eq!(
        bg_reconcile_count(&serve),
        2,
        "offered again after the backoff"
    );
}

#[test]
fn bg_auto_reconcile_stops_retrying_a_failing_model() {
    let mut serve = Serve::mock();
    let mut app = bg_armed_app();
    live_finish(&mut app, &mut serve, "process:c", true);
    for attempt in 1..=3 {
        app.background_retry = None;
        app.handle(Event::Tick, &mut serve);
        let sent: Value = serve
            .sent
            .iter()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .filter(|v| v["cmd"] == "background_reconcile")
            .last()
            .unwrap();
        app.frame(
            json!({"type":"result","id":sent["id"],"ok":true,"data":{
                "started":true,"batch":["process:c"],"completed":false,"interrupted":false
            }}),
            &mut serve,
        );
        assert_eq!(bg_reconcile_count(&serve), attempt);
        assert!(app.background_reconcile_pending.contains("process:c"));
    }
    assert!(
        app.background_wait_prompt,
        "bounded retries wait for the next prompt"
    );
    app.background_retry = None;
    app.handle(Event::Tick, &mut serve);
    assert_eq!(
        bg_reconcile_count(&serve),
        3,
        "no endless automatic retry loop"
    );
    live_finish(&mut app, &mut serve, "process:fresh", true);
    app.handle(Event::Tick, &mut serve);
    assert_eq!(bg_reconcile_count(&serve), 4, "new completion unblocks failed reconciliation");
}

#[test]
fn bg_auto_reconcile_interrupt_waits_for_next_user_prompt() {
    let mut serve = Serve::mock();
    let mut app = bg_armed_app();
    live_finish(&mut app, &mut serve, "process:d", true);
    app.handle(Event::Tick, &mut serve);
    let sent: Value = serve
        .sent
        .iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .find(|v| v["cmd"] == "background_reconcile")
        .unwrap();
    app.frame(
        json!({"type":"result","id":sent["id"],"ok":true,"data":{
            "started":true,"batch":["process:d"],"completed":false,"interrupted":true
        }}),
        &mut serve,
    );
    assert!(!app.busy);
    assert!(app.background_wait_prompt);
    assert!(app.background_reconcile_pending.contains("process:d"));
    app.handle(Event::Tick, &mut serve);
    assert_eq!(
        bg_reconcile_count(&serve),
        1,
        "a stopped automatic turn stays stopped"
    );
    serve.sent.clear();
    app.submit_text(&mut serve, "next question".into(), vec![]);
    assert!(!app.background_wait_prompt);
    assert!(app.background_reconcile_pending.is_empty());
    assert!(app.background_ride_uids.contains("process:d"));
}

#[test]
fn bg_reconcile_safety_blocks_dialogs_and_questions() {
    let mut app = bg_armed_app();
    assert!(app.background_reconcile_safe());
    app.permission = Some(Permission {
        request: 1,
        name: "bash".into(),
        detail: "ls".into(),
        reason: "test".into(),
        brief: String::new(),
        rules: Vec::new(),
    });
    assert!(
        !app.background_reconcile_safe(),
        "permission request blocks it"
    );
    app.permission = None;
    app.choices = Some(Choices {
        question: "pick".into(),
        preview: Vec::new(),
        options: Vec::new(),
        sel: 0,
        suggest: None,
        predicted: false,
        quick: false,
    });
    assert!(
        !app.background_reconcile_safe(),
        "an unanswered choice blocks it"
    );
    app.choices = None;
    app.full_access = Some(false);
    assert!(
        !app.background_reconcile_safe(),
        "a modal confirmation blocks it"
    );
    app.full_access = None;
    app.queue_manage = true;
    assert!(
        !app.background_reconcile_safe(),
        "an open manager blocks it"
    );
    app.queue_manage = false;
    app.deferred.push("/compact".into());
    assert!(
        !app.background_reconcile_safe(),
        "a deferred slash command goes first"
    );
    app.deferred.clear();
    assert!(app.background_reconcile_safe());
}

#[test]
fn bg_auto_reconcile_restart_decline_waits_for_prompt() {
    let mut serve = Serve::mock();
    let mut app = bg_armed_app();
    live_finish(&mut app, &mut serve, "process:e", true);
    app.handle(Event::Tick, &mut serve);
    let sent: Value = serve
        .sent
        .iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .find(|v| v["cmd"] == "background_reconcile")
        .unwrap();
    app.frame(
        json!({"type":"result","id":sent["id"],"ok":true,"data":{
            "started":false,"reason":"restart"
        }}),
        &mut serve,
    );
    assert!(app.background_wait_prompt);
    assert!(app.background_reconcile_pending.contains("process:e"));
    app.handle(Event::Tick, &mut serve);
    assert_eq!(bg_reconcile_count(&serve), 1);
    serve.sent.clear();
    app.submit_text(&mut serve, "hello".into(), vec![]);
    assert!(!app.background_wait_prompt);
    assert!(app.background_ride_uids.contains("process:e"));
    assert!(app.background_reconcile_pending.is_empty());
}

#[test]
fn bg_tasks_stop_wire_up() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/bg 后台检查", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "bg");
    assert_eq!(sent["prompt"], "后台检查");
    app.frame(
            json!({"type": "result", "id": sent["id"], "ok": true, "data": {"task": {"id": "abc", "status": "running"}}}), &mut serve);
    assert!(app.lines.iter().any(|l| l.text.contains("abc")));
    // the start result refreshes the Background Center list at once
    let list1: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(list1["cmd"], "background_list");
    assert!(
        list1.get("allDirs").is_none(),
        "the start refresh keeps the directory default"
    );
    let id1 = list1["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id1, "ok": true, "data": {"items": [
                bg_item("task:abc", "abc", "bg", "后台检查", "/w", "running")
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ▶1"));

    // /tasks asks for the unified list; its reply opens the Background Center
    app.run_slash("/tasks", &mut serve);
    let sent2: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent2["cmd"], "background_list");
    let mut item = bg_item("task:abc", "abc", "bg", "后台检查", "/w", "done");
    item["sessionId"] = json!("sess1");
    item["unread"] = json!(true);
    app.frame(
        json!({"type": "result", "id": sent2["id"], "ok": true,
                "data": {"items": [item], "running": 0, "unread": 1}}),
        &mut serve,
    );
    assert!(
        app.background_manage,
        "the Background Center opened instead of the old list viewer"
    );
    assert!(app.viewer.is_none(), "no old-style list viewer");
    assert!(app.background_items.contains_key("task:abc"));
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✓1"));

    // /stop abc resolves through the SAME item model the panel stops from: the
    // cached item (uid task:abc, id abc) is hit, so background_stop with the uid
    // goes out — the same request the panel's 停止 button sends
    app.run_slash("/stop abc", &mut serve);
    let sent3: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent3["cmd"], "background_stop");
    assert_eq!(
        sent3["uid"], "task:abc",
        "resolved to the uid, like the panel stop"
    );
    assert!(
        sent3["id"].is_u64(),
        "the request id stays the request's: {}",
        sent3["id"]
    );
    // the reply is the item itself: the cache updates from it directly, so no
    // refresh request follows
    let mut stopped = bg_item("task:abc", "abc", "bg", "后台检查", "/w", "stopped");
    stopped["unread"] = json!(true);
    app.frame(
        json!({"type": "result", "id": sent3["id"], "ok": true, "data": stopped.clone()}),
        &mut serve,
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("已停止后台项 abc")),
        "and said so: {:?}",
        app.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    assert!(
        app.background_manage,
        "the direct reply leaves the already-open panel as it is"
    );
    assert_eq!(
        serde_json::from_str::<Value>(serve.sent.last().unwrap()).unwrap()["cmd"],
        "background_stop",
        "no refresh request: the stop reply updated the cache itself"
    );
    assert_eq!(
        app.background_badge_text().as_deref(),
        Some("BG ✓1"),
        "the stopped task left the running count; its unread result stays"
    );

    // the uid form resolves too: /stop task:abc and the panel agree on one surface
    serve.sent.clear();
    app.run_slash("/stop task:abc", &mut serve);
    let sent4: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent4["cmd"], "background_stop");
    assert_eq!(sent4["uid"], "task:abc");
    stopped["note"] = json!("already stopped");
    app.frame(
        json!({"type": "result", "id": sent4["id"], "ok": true, "data": stopped}),
        &mut serve,
    );
}

#[test]
fn stop_resolves_a_reused_display_id_to_the_running_row() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // two rows share the display id p1: a finished history process whose uid
    // sorts FIRST and a running one behind it — the old `.values().find` picked
    // the finished row and /stop p1 stopped the wrong item
    for (uid, status) in [("process:100:1", "done"), ("process:900:2", "running")] {
        app.background_items.insert(
            uid.into(),
            serde_json::from_value::<BgWorkItem>(json!({
                "uid": uid, "id": "p1", "kind": "process", "title": "tail -f x",
                "cwd": "/w", "status": status, "startedAt": "2026-12-19T00:00:00Z",
                "unread": false, "onComplete": "continue"
            }))
            .unwrap(),
        );
    }

    // /stop p1 targets the RUNNING row, not the lexicographically-first one
    app.run_slash("/stop p1", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "background_stop");
    assert_eq!(
        sent["uid"], "process:900:2",
        "the running row owns the reused display id"
    );

    // the exact uid form still targets its own row
    serve.sent.clear();
    app.run_slash("/stop process:100:1", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "background_stop");
    assert_eq!(
        sent["uid"], "process:100:1",
        "an exact uid needs no guessing"
    );

    // two running rows with the same id: ambiguous — say so and send NOTHING
    serve.sent.clear();
    app.background_items.insert(
        "process:10:3".into(),
        serde_json::from_value::<BgWorkItem>(json!({
            "uid": "process:10:3", "id": "p1", "kind": "process", "title": "第二个 p1",
            "cwd": "/w", "status": "running", "startedAt": "2026-12-19T00:01:00Z",
            "unread": false, "onComplete": "continue"
        }))
        .unwrap(),
    );
    app.run_slash("/stop p1", &mut serve);
    assert!(
        serve.sent.is_empty(),
        "an ambiguous id stops nothing: {:?}",
        serve.sent
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("不唯一") && l.text.contains("按 s")),
        "the refusal points at the panel's stop, not an invisible uid: {:?}",
        app.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
}

#[test]
fn stop_of_a_reused_id_with_no_running_row_says_nothing_to_stop() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // two FINISHED rows share the display id p1: there is no running item to
    // stop, so the notice must not point at the panel's stop key (inert here)
    for (uid, status) in [("process:100:1", "done"), ("process:900:2", "failed")] {
        app.background_items.insert(
            uid.into(),
            serde_json::from_value::<BgWorkItem>(json!({
                "uid": uid, "id": "p1", "kind": "process", "title": "tail -f x",
                "cwd": "/w", "status": status, "startedAt": "2026-12-19T00:00:00Z",
                "unread": false, "onComplete": "continue"
            }))
            .unwrap(),
        );
    }
    app.run_slash("/stop p1", &mut serve);
    assert!(
        serve.sent.is_empty(),
        "no running match stops nothing: {:?}",
        serve.sent
    );
    let last = app.lines.last().unwrap();
    assert!(
        last.text.contains("没有运行中的匹配项"),
        "the notice says there is nothing running to stop: {:?}",
        last.text
    );
    assert!(
        !last.text.contains("按 s"),
        "it must not point at the stop key, which is inert on finished rows: {:?}",
        last.text
    );
}

#[test]
fn session_switch_is_refused_while_a_turn_runs() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let mut item = bg_item("task:c1", "c1", "bg", "写文档", "/w", "done");
    item["sessionId"] = json!("sess-9");
    app.background_items.insert(
        "task:c1".into(),
        serde_json::from_value::<BgWorkItem>(item).unwrap(),
    );
    app.background_manage = true;
    app.session_full = "sess-parent".into();
    app.busy = true;

    // c while busy: the switch would tear down the running turn's stream and
    // serve child, and /back restores navigation, not the interrupted round —
    // refuse it with a quiet notice and send nothing
    serve.sent.clear();
    app.key(KeyCode::Char('c').into(), &mut serve);
    assert!(
        serve.sent.is_empty(),
        "no session_resolve while busy: {:?}",
        serve.sent
    );
    assert!(
        app.lines.iter().any(|l| l.text.contains("回合进行中")),
        "the refusal says a turn is running: {:?}",
        app.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    assert_eq!(app.session_full, "sess-parent", "no switch happened");

    // idle: the same key switches, and /back returns to the parent
    app.busy = false;
    app.key(KeyCode::Char('c').into(), &mut serve);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "session_resolve");
    assert_eq!(req["session"], "sess-9");
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true, "data": {"id": "sess-9"}}),
        &mut serve,
    );
    assert_eq!(app.respawn.take(), Some(Some("sess-9".into())));
    app.switch_session(Some("sess-9".into()));
    app.run_slash("/back", &mut serve);
    assert_eq!(
        app.respawn.take(),
        Some(Some("sess-parent".into())),
        "/back walks back to the session the panel was opened from"
    );
}

/// The busy gate runs at request time, but the resolve reply lands later: a
/// turn started in between must not be torn down by the late switch. The
/// reply handler re-checks and refuses at the reply boundary instead.
#[test]
fn resolve_reply_arriving_after_a_turn_started_leaves_the_turn_alone() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let mut item = bg_item("task:c4", "c4", "bg", "写文档", "/w", "done");
    item["sessionId"] = json!("sess-7");
    app.background_items.insert(
        "task:c4".into(),
        serde_json::from_value::<BgWorkItem>(item).unwrap(),
    );
    app.background_manage = true;
    app.session_full = "sess-parent".into();

    // idle: the panel's 会话 sends the resolve (the request-time gate passes)
    app.key(KeyCode::Char('c').into(), &mut serve);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "session_resolve");
    assert_eq!(req["session"], "sess-7");

    // before the reply lands, the user starts a turn
    app.busy = true;
    app.pending.push((7777, Pending::Status));
    app.stream = "部分输出".into();

    // the successful resolve reply arrives: it must NOT switch — no respawn,
    // no nav-history mutation, the running turn's stream and pending replies
    // intact, and a muted refusal saying the switch was dropped
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true, "data": {"id": "sess-7"}}),
        &mut serve,
    );
    assert_eq!(app.respawn, None, "no respawn while a turn runs");
    assert_eq!(app.session_full, "sess-parent", "no switch happened");
    assert!(app.nav_back.is_empty(), "nav history untouched");
    assert!(app.nav_forward.is_empty(), "nav history untouched");
    assert!(
        app.pending.iter().any(|(id, _)| *id == 7777),
        "the turn's pending replies survive"
    );
    assert_eq!(app.stream, "部分输出", "the turn's stream survives");
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("回合进行中") && l.text.contains("取消切换")),
        "a muted refusal drops the resolve: {:?}",
        app.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );

    // idle again: the same panel action still switches (the normal flow)
    app.busy = false;
    app.key(KeyCode::Char('c').into(), &mut serve);
    let req2: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req2["cmd"], "session_resolve");
    app.frame(
        json!({"type": "result", "id": req2["id"], "ok": true, "data": {"id": "sess-7"}}),
        &mut serve,
    );
    assert_eq!(
        app.respawn.take(),
        Some(Some("sess-7".into())),
        "idle at reply time, the switch happens as before"
    );
}

#[test]
fn stop_reply_reports_what_actually_happened() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    let mut worker = bg_item("task:t9", "t9", "task", "worker", "/w", "running");
    worker["logFile"] = Value::Null;
    app.background_items.insert(
        "task:t9".into(),
        serde_json::from_value::<BgWorkItem>(worker).unwrap(),
    );

    // a task worker has no stop command: the reply comes back still running with
    // the note — that is NOT a success, and the row/badge stay running
    app.run_slash("/stop t9", &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
                "data": {"uid": "task:t9", "id": "t9", "kind": "task", "title": "worker",
                    "cwd": "/w", "status": "running", "startedAt": "2026-12-19T00:00:00Z",
                    "unread": false, "onComplete": "notify",
                    "note": "task workers have no stop command; the worker keeps running"}}),
        &mut serve,
    );
    let last = app.lines.last().unwrap();
    assert_ne!(
        last.tone,
        Tone::Success,
        "nothing was stopped, no success claim: {:?}",
        (last.tone, &last.text)
    );
    assert!(
        last.text.contains("keeps running"),
        "the note is quoted: {:?}",
        last.text
    );
    assert_eq!(
        app.background_items["task:t9"].status,
        BgStatus::Running,
        "the row stays running"
    );
    assert_eq!(
        app.background_badge_text().as_deref(),
        Some("BG ▶1"),
        "the badge still counts it"
    );

    // an already-finished no-op is informational too, not a fresh success claim
    app.run_slash("/stop t9", &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
                "data": {"uid": "task:t9", "id": "t9", "kind": "task", "title": "worker",
                    "cwd": "/w", "status": "done", "startedAt": "2026-12-19T00:00:00Z",
                    "unread": false, "onComplete": "notify",
                    "note": "worker already finished"}}),
        &mut serve,
    );
    let last = app.lines.last().unwrap();
    assert_ne!(last.tone, Tone::Success);
    assert!(last.text.contains("无需"), "no-op said so: {:?}", last.text);

    // a real stop: the reply says stopped with no note → success
    app.run_slash("/stop t9", &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
                "data": {"uid": "task:t9", "id": "t9", "kind": "task", "title": "worker",
                    "cwd": "/w", "status": "stopped", "startedAt": "2026-12-19T00:00:00Z",
                    "unread": false, "onComplete": "notify"}}),
        &mut serve,
    );
    let last = app.lines.last().unwrap();
    assert_eq!(last.tone, Tone::Success, "{:?}", last.text);
    assert!(last.text.contains("已停止"), "{:?}", last.text);
}

#[test]
fn log_reply_distinguishes_malformed_from_an_empty_tail() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.background_items.insert(
        "task:m1".into(),
        serde_json::from_value::<BgWorkItem>(bg_item("task:m1", "m1", "bg", "跑", "/w", "done"))
            .unwrap(),
    );

    // a reply with no log field (or a non-string one) is a protocol break:
    // an error, not a silently blank viewer
    app.background_action(&mut serve, BgAction::Log("task:m1".into()));
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_show");
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true,
                "data": {"uid": "task:m1", "id": "m1", "kind": "bg", "title": "跑",
                    "cwd": "/w", "status": "done", "startedAt": "2026-12-19T00:00:00Z",
                    "unread": false, "onComplete": "notify"}}),
        &mut serve,
    );
    assert!(app.viewer.is_none(), "no blank viewer on a malformed reply");
    assert!(
        app.lines.last().unwrap().text.contains("log"),
        "the error names the missing log: {:?}",
        app.lines.last().unwrap().text
    );

    // log:"" is a legitimate empty tail: the viewer opens and says so.
    // No fixture restore needed — the malformed reply above left the
    // cached row (and its log path) untouched, so this press re-asks serve.
    app.background_action(&mut serve, BgAction::Log("task:m1".into()));
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true,
                "data": {"uid": "task:m1", "id": "m1", "kind": "bg", "title": "跑",
                    "cwd": "/w", "status": "done", "startedAt": "2026-12-19T00:00:00Z",
                    "unread": false, "onComplete": "notify", "log": ""}}),
        &mut serve,
    );
    let v = app.viewer.as_ref().expect("the empty tail still opens");
    assert!(v.read_only);
    assert!(v.text.contains("没有输出"), "{:?}", v.text);
}

/// A malformed show reply must not poison the cached row: the previous log
/// path stays, so the next 日志 press retries serve instead of refusing
/// locally on a cache the bad reply emptied.
#[test]
fn malformed_log_reply_keeps_the_cached_log_path_retryable() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.background_items.insert(
        "task:m2".into(),
        serde_json::from_value::<BgWorkItem>(bg_item("task:m2", "m2", "bg", "跑", "/w", "done"))
            .unwrap(),
    );

    // a reply with no `log` string is a protocol break: an error, no viewer
    app.background_action(&mut serve, BgAction::Log("task:m2".into()));
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_show");
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true,
                "data": {"uid": "task:m2", "id": "m2", "kind": "bg", "title": "跑",
                    "cwd": "/w", "status": "done", "startedAt": "2026-12-19T00:00:00Z",
                    "unread": false, "onComplete": "notify"}}),
        &mut serve,
    );
    assert!(app.viewer.is_none(), "no blank viewer on a malformed reply");
    assert!(
        app.lines.last().unwrap().text.contains("log"),
        "the error names the missing log: {:?}",
        app.lines.last().unwrap().text
    );
    assert_eq!(
        app.background_items
            .get("task:m2")
            .and_then(|i| i.log_file.as_deref()),
        Some("/tmp/task:m2.log"),
        "the malformed reply left the cached log path alone"
    );

    // the next 日志 press retries serve — no fixture restore in between
    app.background_action(&mut serve, BgAction::Log("task:m2".into()));
    let retry: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        retry["cmd"], "background_show",
        "the retry asked serve again"
    );
    assert_eq!(retry["uid"], "task:m2");
}

#[test]
fn mark_read_keeps_the_selection_on_the_same_row() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    let mut u1 = bg_item("task:u1", "u1", "bg", "第一个完成", "/w", "done");
    u1["unread"] = json!(true);
    let mut u2 = bg_item("task:u2", "u2", "bg", "第二个完成", "/w", "done");
    u2["unread"] = json!(true);
    app.background_items.insert(
        "task:u1".into(),
        serde_json::from_value::<BgWorkItem>(u1).unwrap(),
    );
    app.background_items.insert(
        "task:u2".into(),
        serde_json::from_value::<BgWorkItem>(u2).unwrap(),
    );
    let uids = app.background_visible_uids();
    assert_eq!(uids, vec!["task:u1", "task:u2"], "both unread");
    app.background_sel = 0; // ❯ on u1

    // the mark-read reply moves u1 out of 新的完成 into 历史: the selection must
    // follow u1, not leave the number on u2
    app.background_action(&mut serve, BgAction::MarkRead("task:u1".into()));
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true,
                "data": {"marked": ["task:u1"], "unread": 1}}),
        &mut serve,
    );
    let uids = app.background_visible_uids();
    assert_eq!(
        uids.get(app.background_sel),
        Some(&"task:u1".to_string()),
        "the selection followed the row it marked: {uids:?} sel {}",
        app.background_sel
    );
    // and the badge's unread-only ✓ is gone after the mark-read reply
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✓1"));
    app.background_action(&mut serve, BgAction::MarkRead("task:u2".into()));
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true,
                "data": {"marked": ["task:u2"], "unread": 0}}),
        &mut serve,
    );
    assert_eq!(
        app.background_badge_text(),
        None,
        "no running, nothing unread → no badge"
    );
}

#[test]
fn bg_badge_tracks_running_unread_and_empty_states() {
    let mut app = App::new();
    assert_eq!(app.background_badge_text(), None, "no items → hidden");
    assert!(!app.background_badge_visible());
    app.background_items.insert(
        "task:a".into(),
        serde_json::from_value::<BgWorkItem>(json!({
            "uid": "task:a", "id": "a", "kind": "bg", "title": "跑测试", "cwd": "/w",
            "status": "running", "startedAt": "2026-12-19T00:00:00Z",
            "unread": false, "onComplete": "notify"
        }))
        .unwrap(),
    );
    app.background_items.insert(
        "process:1:2".into(),
        serde_json::from_value::<BgWorkItem>(json!({
            "uid": "process:1:2", "id": "p1", "kind": "process", "title": "tail -f x",
            "cwd": "/w", "status": "running", "startedAt": "2026-12-19T00:00:00Z",
            "unread": false, "onComplete": "continue"
        }))
        .unwrap(),
    );
    assert_eq!(
        app.background_badge_text().as_deref(),
        Some("BG ▶2"),
        "two running → the count"
    );
    // one done unread: the badge flips to the unread count (nothing runs any more)
    app.background_items.get_mut("task:a").unwrap().status = BgStatus::Done;
    app.background_items.get_mut("task:a").unwrap().unread = true;
    app.background_items.get_mut("process:1:2").unwrap().status = BgStatus::Done;
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✓1"));
    // read: no badge again
    app.background_items.get_mut("task:a").unwrap().unread = false;
    assert_eq!(app.background_badge_text(), None);
    // a failed unread item counts as ✗, not ✓
    app.background_items.get_mut("task:a").unwrap().status = BgStatus::Failed;
    app.background_items.get_mut("task:a").unwrap().unread = true;
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✗1"));
    // running and attention counts show together: `BG ▶n · ✗m · ✓k`
    app.background_items.get_mut("process:1:2").unwrap().status = BgStatus::Running;
    app.background_items.insert(
        "task:b".into(),
        serde_json::from_value::<BgWorkItem>(json!({
            "uid": "task:b", "id": "b", "kind": "bg", "title": "通知我", "cwd": "/w",
            "status": "done", "startedAt": "2026-12-19T00:00:00Z",
            "unread": true, "onComplete": "notify"
        }))
        .unwrap(),
    );
    app.serve_cwd = Some("/w".into());
    assert_eq!(
        app.background_badge_text().as_deref(),
        Some("BG ▶1 · ✗1 · ✓1"),
        "running first, then failures, then notify results"
    );
}

#[test]
fn bg_badge_and_strip_exclude_services_watchers_and_persistent() {
    let mut app = App::new();
    app.serve_cwd = Some("/w".into());
    // two jobs and three resources, all running
    app.background_items.insert(
        "task:job1".into(),
        serde_json::from_value::<BgWorkItem>(json!({
            "uid": "task:job1", "id": "job1", "kind": "bg", "title": "build", "cwd": "/w",
            "status": "running", "startedAt": "2026-12-19T00:00:00Z",
            "unread": false, "onComplete": "notify"
        }))
        .unwrap(),
    );
    app.background_items.insert(
        "process:1:1".into(),
        serde_json::from_value::<BgWorkItem>(json!({
            "uid": "process:1:1", "id": "1", "kind": "process", "title": "test", "cwd": "/w",
            "status": "running", "startedAt": "2026-12-19T00:01:00Z",
            "unread": false, "onComplete": "continue"
        }))
        .unwrap(),
    );
    app.background_items.insert(
        "process:svc:1".into(),
        serde_json::from_value::<BgWorkItem>(json!({
            "uid": "process:svc:1", "id": "svc", "kind": "process", "title": "dev server",
            "cwd": "/w", "status": "running", "startedAt": "2026-12-19T00:02:00Z",
            "resourceKind": "service", "unread": false, "onComplete": "continue"
        }))
        .unwrap(),
    );
    app.background_items.insert(
        "process:watch:1".into(),
        serde_json::from_value::<BgWorkItem>(json!({
            "uid": "process:watch:1", "id": "watch", "kind": "process", "title": "watcher",
            "cwd": "/w", "status": "running", "startedAt": "2026-12-19T00:03:00Z",
            "resourceKind": "watcher", "unread": false, "onComplete": "continue"
        }))
        .unwrap(),
    );
    app.background_items.insert(
        "process:persistent:1".into(),
        serde_json::from_value::<BgWorkItem>(json!({
            "uid": "process:persistent:1", "id": "persistent", "kind": "process",
            "title": "database", "cwd": "/w", "status": "running",
            "startedAt": "2026-12-19T00:04:00Z", "resourceKind": "persistent",
            "unread": false, "onComplete": "continue"
        }))
        .unwrap(),
    );
    // badge counts only the two jobs
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ▶2"));
    // the pinned strip takes only the two jobs too
    let running = app.background_running_items();
    assert_eq!(running.len(), 2);
    assert!(running.iter().all(|i| !i.is_resource()));
    // all five are visible in the panel, however
    assert_eq!(app.background_visible_uids().len(), 5);
    // and all five are manageable: running resources still get a Stop action
    for uid in [
        "task:job1",
        "process:1:1",
        "process:svc:1",
        "process:watch:1",
        "process:persistent:1",
    ] {
        let it = app.background_items.get(uid).unwrap();
        assert!(
            app.background_row_actions(it)
                .iter()
                .any(|(_, a)| matches!(a, BgAction::Stop(_))),
            "{uid} is running and must offer Stop"
        );
    }
    // a finished resource does not raise the unread badge either
    app.background_items
        .get_mut("process:svc:1")
        .unwrap()
        .status = BgStatus::Done;
    app.background_items
        .get_mut("process:svc:1")
        .unwrap()
        .unread = true;
    assert_eq!(
        app.background_badge_text().as_deref(),
        Some("BG ▶2"),
        "the done service does not add ✓"
    );
}

#[test]
fn bg_services_only_never_raise_badge_or_strip() {
    let mut app = App::new();
    app.background_items.insert(
        "process:svc:1".into(),
        serde_json::from_value::<BgWorkItem>(json!({
            "uid": "process:svc:1", "id": "svc", "kind": "process", "title": "api",
            "cwd": "/w", "status": "running", "startedAt": "2026-12-19T00:00:00Z",
            "resourceKind": "service", "unread": false, "onComplete": "continue"
        }))
        .unwrap(),
    );
    assert_eq!(
        app.background_badge_text(),
        None,
        "a service alone is silent"
    );
    assert!(!app.background_badge_visible());
    assert!(app.background_running_items().is_empty());
    // but it is in the panel and can be stopped
    assert_eq!(app.background_visible_uids(), vec!["process:svc:1"]);
    let it = app.background_items.get("process:svc:1").unwrap();
    assert!(
        app.background_row_actions(it)
            .iter()
            .any(|(_, a)| matches!(a, BgAction::Stop(_)))
    );
    // and it still wants the animation tick while running
    app.animations = true;
    assert!(
        !app.wants_animation(),
        "services do not spin the thinking wave"
    );
}
