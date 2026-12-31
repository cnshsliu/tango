use super::*;

#[test]
fn tasks_opens_the_background_center_not_the_old_viewer() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "background_list");
    assert!(
        matches!(
            app.pending.last(),
            Some((_, Pending::BackgroundList { open: true }))
        ),
        "the open intent rides the request"
    );
    // hello has not run: nothing requested the list before /tasks did
    assert_eq!(serve.sent.len(), 1);
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                bg_item("task:b1", "b1", "bg", "跑一次构建", "/w", "running")
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert!(app.background_manage, "the panel opened on the reply");
    assert!(app.viewer.is_none(), "the old /tasks viewer never opens");
    assert!(app.background_items.contains_key("task:b1"));
    assert!(
        app.pending
            .iter()
            .all(|(_, p)| !matches!(p, Pending::BackgroundList { .. })),
        "the open request was consumed by its own reply"
    );
    // the badge cache is filled too, so the rule shows the running count
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ▶1"));
    // a failed list does not open anything
    let mut app2 = App::new();
    let mut serve2 = Serve::mock();
    app2.run_slash("/tasks", &mut serve2);
    let sent: Value = serde_json::from_str(&serve2.sent[0]).unwrap();
    app2.frame(
        json!({"type": "result", "id": sent["id"], "ok": false, "error": "boom"}),
        &mut serve2,
    );
    assert!(!app2.background_manage);
    assert!(app2.lines.iter().any(|l| l.text.contains("boom")));
}

#[test]
fn hello_requests_the_background_list_once_and_opens_nothing() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type": "hello", "sessionId": "12345678", "model": "mock/mock", "mode": "ask"}),
        &mut serve,
    );
    let lists = serve
        .sent
        .iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|v| v["cmd"] == "background_list")
        .count();
    assert_eq!(lists, 1, "hello fills the badge cache exactly once");
    assert!(
        app.pending
            .iter()
            .any(|(_, p)| matches!(p, Pending::BackgroundList { open: false })),
        "startup's refresh is cache-only: it never opens the panel"
    );
    let sent: Value = serde_json::from_str(
        serve
            .sent
            .iter()
            .find(|s| s.contains("background_list"))
            .unwrap(),
    )
    .unwrap();
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                bg_item("task:c1", "c1", "bg", "后台任务", "/w", "running")
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert!(
        !app.background_manage,
        "existing work shows in the badge without a prompt"
    );
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ▶1"));
}

/// The open intent rides its own request: hello's cache-only refresh (slow or not)
/// must never open the manager, and /tasks' reply must open it even when the
/// cache-only request answered (or failed) first.
#[test]
fn bg_open_intent_rides_the_request_not_the_shared_flag() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type": "hello", "sessionId": "12345678", "model": "mock/mock", "mode": "ask"}),
        &mut serve,
    );
    let a: Value = serde_json::from_str(
        serve
            .sent
            .iter()
            .find(|s| s.contains("background_list"))
            .unwrap(),
    )
    .unwrap();
    // /tasks asks again, this time meaning to open
    app.run_slash("/tasks", &mut serve);
    let b: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_ne!(a["id"], b["id"], "two list requests are in flight");
    // A's cache-only success lands first: the badge cache fills, nothing opens
    app.frame(
        json!({"type": "result", "id": a["id"], "ok": true, "data": {"items": [
                bg_item("task:r1", "r1", "bg", "跑测试", "/w", "running")
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert!(
        !app.background_manage,
        "a cache-only reply never opens the panel"
    );
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ▶1"));
    assert!(app.viewer.is_none());
    // B lands: now the panel opens
    app.frame(
        json!({"type": "result", "id": b["id"], "ok": true, "data": {"items": [
                bg_item("task:r1", "r1", "bg", "跑测试", "/w", "running")
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert!(app.background_manage, "the explicit /tasks open opened it");
    assert!(app.viewer.is_none(), "no old-style list viewer");
}

/// A failing cache-only refresh must not eat the /tasks open intent: its own
/// request carries it, so B still opens after A went wrong.
#[test]
fn bg_a_failed_cache_only_list_never_cancels_a_pending_open() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type": "hello", "sessionId": "12345678", "model": "mock/mock", "mode": "ask"}),
        &mut serve,
    );
    let a: Value = serde_json::from_str(
        serve
            .sent
            .iter()
            .find(|s| s.contains("background_list"))
            .unwrap(),
    )
    .unwrap();
    app.run_slash("/tasks", &mut serve);
    let b: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(
        json!({"type": "result", "id": a["id"], "ok": false, "error": "slow disk"}),
        &mut serve,
    );
    assert!(
        app.lines.iter().any(|l| l.text.contains("slow disk")),
        "the failure is reported"
    );
    assert!(!app.background_manage);
    app.frame(
        json!({"type": "result", "id": b["id"], "ok": true, "data": {"items": [
                bg_item("task:r2", "r2", "bg", "跑测试", "/w", "running")
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert!(
        app.background_manage,
        "the cache-only failure did not cancel the open"
    );
}

/// A failed /tasks opens nothing and leaves no stale intent: the later
/// cache-only reply must not open the manager either.
#[test]
fn bg_a_failed_open_leaves_nothing_half_open() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type": "hello", "sessionId": "12345678", "model": "mock/mock", "mode": "ask"}),
        &mut serve,
    );
    let a: Value = serde_json::from_str(
        serve
            .sent
            .iter()
            .find(|s| s.contains("background_list"))
            .unwrap(),
    )
    .unwrap();
    app.run_slash("/tasks", &mut serve);
    let b: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(
        json!({"type": "result", "id": b["id"], "ok": false, "error": "boom"}),
        &mut serve,
    );
    assert!(!app.background_manage);
    assert!(app.lines.iter().any(|l| l.text.contains("boom")));
    app.frame(
        json!({"type": "result", "id": a["id"], "ok": true, "data": {"items": [
                bg_item("task:r3", "r3", "bg", "跑测试", "/w", "running")
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert!(
        !app.background_manage,
        "a cache-only reply never opens the panel, not even after a failure"
    );
}

/// A cache-only success while the log viewer is open fills the badge cache and
/// touches nothing else: the viewer stays, the panel stays as it is.
#[test]
fn bg_cache_only_list_success_leaves_the_log_viewer_alone() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type": "hello", "sessionId": "12345678", "model": "mock/mock", "mode": "ask"}),
        &mut serve,
    );
    let a: Value = serde_json::from_str(
        serve
            .sent
            .iter()
            .find(|s| s.contains("background_list"))
            .unwrap(),
    )
    .unwrap();
    app.run_slash("/tasks", &mut serve);
    let b: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(
        json!({"type": "result", "id": b["id"], "ok": true, "data": {"items": [
                bg_item("task:r4", "r4", "bg", "跑测试", "/w", "running")
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert!(app.background_manage);
    // open the row's log
    app.key(KeyCode::Enter.into(), &mut serve);
    let show: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(show["cmd"], "background_show");
    app.frame(
        json!({"type": "result", "id": show["id"], "ok": true,
                "data": {"uid": "task:r4", "id": "r4", "kind": "bg", "title": "跑测试",
                    "cwd": "/w", "status": "running", "startedAt": "2026-12-19T00:00:00Z",
                    "unread": false, "onComplete": "notify", "log": "step 1"}}),
        &mut serve,
    );
    assert!(app.viewer.is_some(), "the log viewer opened");
    // the slow cache-only refresh lands last: it must not clear the viewer
    app.frame(
        json!({"type": "result", "id": a["id"], "ok": true, "data": {"items": [
                bg_item("task:r4", "r4", "bg", "跑测试", "/w", "running")
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert!(
        app.viewer.is_some(),
        "a cache-only refresh never clears the viewer"
    );
    assert!(app.background_manage, "and never opens or closes the panel");
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ▶1"));
}

/// An id the item model has never cached keeps the old registry stop (`stop_task`,
/// what a `tango bg` task not yet in the TUI's cache answers to), and its success
/// still refreshes the badge cache cache-only: the panel stays as it is.
#[test]
fn bg_stop_falls_back_to_the_registry_stop_for_uncached_ids() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.background_items.insert(
        "task:zz".into(),
        serde_json::from_value::<BgWorkItem>(bg_item(
            "task:zz",
            "zz7",
            "bg",
            "跑测试",
            "/w",
            "running",
        ))
        .unwrap(),
    );
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ▶1"));
    // t9 is in no registry row of this cache: the old path stops it
    app.run_slash("/stop t9", &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        sent["cmd"], "stop_task",
        "uncached ids keep the registry stop"
    );
    assert_eq!(sent["task"], "t9");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
                "data": {"task": {"id": "t9", "status": "stopped"}}}),
        &mut serve,
    );
    let last: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        last["cmd"], "background_list",
        "the success asked for a fresh list"
    );
    assert!(
        !app.background_manage,
        "the refresh is cache-only: no panel opens"
    );
    // the stopped item arrives: the badge empties
    app.frame(
        json!({"type": "result", "id": last["id"], "ok": true, "data": {"items": [
                bg_item("task:zz", "zz7", "bg", "跑测试", "/w", "stopped")
            ], "running": 0, "unread": 0}}),
        &mut serve,
    );
    assert_eq!(app.background_badge_text(), None, "the badge went quiet");
    assert!(!app.background_manage);
}

/// A row without the thing an action needs says so quietly and sends nothing:
/// no log file → no background_show, no worktree → no file-manager open (and no
/// fall-back to the item's cwd), no session → no /resume. A worktree that IS
/// there opens as a read-only path view without any serve command.
#[test]
fn bg_unavailable_rows_say_so_and_send_nothing() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let mut nolog = bg_item("task:n1", "n1", "task", "没日志的", "/w", "done");
    nolog["logFile"] = Value::Null;
    let mut nowt = bg_item("task:n2", "n2", "task", "没工作树的", "/w", "done");
    nowt["worktree"] = Value::Null;
    let mut wt = bg_item("task:n3", "n3", "task", "有工作树的", "/other", "done");
    wt["worktree"] = json!("/other/bg-n3");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                nolog, nowt, wt
            ], "running": 0, "unread": 0}}),
        &mut serve,
    );
    assert!(app.background_manage);
    let idx = |app: &App, uid: &str| {
        app.background_visible_uids()
            .iter()
            .position(|u| u == uid)
            .unwrap()
    };

    // 日志 on a row with no log file: a muted notice, no command
    app.background_sel = idx(&app, "task:n1");
    serve.sent.clear();
    app.key(KeyCode::Enter.into(), &mut serve);
    assert!(
        app.lines
            .iter()
            .any(|l| l.tone == Tone::Muted && l.text.contains("没有日志")),
        "the missing log is said quietly: {:?}",
        app.lines
            .iter()
            .map(|l| (&l.text, l.tone))
            .collect::<Vec<_>>()
    );
    assert!(
        serve.sent.is_empty(),
        "no log file, no command: {:?}",
        serve.sent
    );

    // 工作树 on a row with no worktree: a muted notice, no command, and NO
    // fall-back open of the item's own cwd
    app.background_sel = idx(&app, "task:n2");
    app.key(KeyCode::Char('w').into(), &mut serve);
    assert!(
        app.lines
            .iter()
            .any(|l| l.tone == Tone::Muted && l.text.contains("没有工作树")),
        "the missing worktree is said quietly"
    );
    assert!(
        serve.sent.is_empty(),
        "no worktree, no command: {:?}",
        serve.sent
    );
    assert!(
        !app.lines.iter().any(|l| l.text.contains("📂")),
        "the cwd is not opened as a stand-in"
    );

    // 工作树 on a row WITH one: the read-only path view (file manager), still
    // without any serve command
    serve.sent.clear();
    app.background_sel = idx(&app, "task:n3");
    app.key(KeyCode::Char('w').into(), &mut serve);
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("📂") && l.text.contains("/other/bg-n3")),
        "the worktree path view opened: {:?}",
        app.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    assert!(
        serve.sent.is_empty(),
        "revealing a worktree sends nothing: {:?}",
        serve.sent
    );
}

/// Restarting tango replays the persisted list through the quiet cache-only
/// refresh: a finished item from before lands under History (never Running),
/// the badge stays quiet, the panel stays closed and no reconcile goes out
/// before the user's first prompt in this serve.
#[test]
fn bg_restart_history_is_quiet_and_stays_out_of_running() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type": "hello", "sessionId": "12345678", "model": "mock/mock", "mode": "ask"}),
        &mut serve,
    );
    let a: Value = serde_json::from_str(
        serve
            .sent
            .iter()
            .find(|s| s.contains("background_list"))
            .unwrap(),
    )
    .unwrap();
    let mut stale = bg_item("task:p1", "p1", "bg", "上次的构建", "/w", "done");
    stale["endedAt"] = json!("2026-12-18T23:00:00Z");
    let mut stale_fail = bg_item("task:p2", "p2", "bg", "上次的部署", "/w", "failed");
    stale_fail["endedAt"] = json!("2026-12-18T23:30:00Z");
    app.frame(
        json!({"type": "result", "id": a["id"], "ok": true, "data": {"items": [
                stale, stale_fail
            ], "running": 0, "unread": 0}}),
        &mut serve,
    );
    assert!(
        !app.background_manage,
        "the restart replay never opens the panel"
    );
    assert_eq!(
        app.background_badge_text(),
        None,
        "a persisted finished item is no running count and nothing unread"
    );
    let rows = app.background_panel_rows();
    assert!(
        matches!(&rows[0], BgPanelRow::Section(s) if s.contains("历史") || s.contains("History")),
        "the persisted items sit under History, not Running: {rows:?}"
    );
    assert_eq!(
        rows.len(),
        3,
        "one section header, two history rows: {rows:?}"
    );
    app.handle(Event::Tick, &mut serve);
    app.handle(Event::Tick, &mut serve);
    assert!(
        serve
            .sent
            .iter()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .all(|v| v["cmd"] != "background_reconcile"),
        "restart history must not start an automatic turn: {:?}",
        serve.sent
    );
}

/// Stopping the last visible row shrinks the selection to the empty list safely:
/// the index clamps to 0 and the wheel (or a stray enter) can do nothing wrong.
#[test]
fn bg_stopping_the_last_visible_row_empties_the_selection_safely() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                bg_item("task:y1", "y1", "bg", "唯一的在跑", "/w", "running")
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert!(app.background_manage);
    app.key(KeyCode::Char('f').into(), &mut serve);
    assert_eq!(app.background_filter, BgFilter::Running);
    assert_eq!(app.background_visible_uids(), vec!["task:y1"]);
    app.key(KeyCode::Char('s').into(), &mut serve);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_stop");
    assert_eq!(req["uid"], "task:y1");
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true,
                "data": {"uid": "task:y1", "id": "y1", "kind": "bg", "title": "唯一的在跑",
                    "cwd": "/w", "status": "stopped", "startedAt": "2026-12-19T00:00:00Z",
                    "unread": false, "onComplete": "notify"}}),
        &mut serve,
    );
    assert!(
        app.background_visible_uids().is_empty(),
        "the Running filter has nothing left"
    );
    assert_eq!(
        app.background_sel, 0,
        "the empty list holds the selection at 0"
    );
    for kind in [MouseEventKind::ScrollUp, MouseEventKind::ScrollDown] {
        app.handle(
            Event::Mouse(crossterm::event::MouseEvent {
                kind,
                column: 5,
                row: 5,
                modifiers: KeyModifiers::NONE,
            }),
            &mut serve,
        );
        assert_eq!(
            app.background_sel, 0,
            "the wheel stays inside the empty list"
        );
    }
    serve.sent.clear();
    app.key(KeyCode::Enter.into(), &mut serve);
    assert!(
        serve.sent.is_empty(),
        "an empty list acts on nothing: {:?}",
        serve.sent
    );
}

/// `d` asks for every directory and its refresh reply (cache-only) can bring an
/// item the cache never had: it appears at once, while the manager stays open.
#[test]
fn bg_dir_toggle_refresh_pulls_in_previously_uncached_items() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                bg_item("task:r1", "r1", "bg", "这边的", "/w", "running")
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert!(app.background_manage);
    assert_eq!(app.background_visible_uids(), vec!["task:r1"]);
    app.key(KeyCode::Char('d').into(), &mut serve);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_list");
    assert_eq!(req["allDirs"], true);
    // the wide reply carries a remote history row the narrow reply never had
    let mut remote = bg_item("task:r2", "r2", "bg", "那边的", "/other", "done");
    remote["worktree"] = json!("/other");
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true, "data": {"items": [
                bg_item("task:r1", "r1", "bg", "这边的", "/w", "running"),
                remote
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert!(
        app.background_manage,
        "the cache-only refresh keeps the manager open"
    );
    assert_eq!(
        app.background_visible_uids(),
        vec!["task:r1", "task:r2"],
        "the uncached remote item appeared"
    );
    assert_eq!(app.background_sel, 0);
    assert_eq!(
        app.background_badge_text().as_deref(),
        Some("BG ▶1"),
        "a remote finished item is no running count"
    );
}

/// A list reply without an items array keeps the last good cache and says what
/// was wrong; a show/stop reply with no item object reports that, not "error: ?".
#[test]
fn bg_a_malformed_envelope_keeps_the_cache_and_says_so() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type": "hello", "sessionId": "12345678", "model": "mock/mock", "mode": "ask"}),
        &mut serve,
    );
    let a: Value = serde_json::from_str(
        serve
            .sent
            .iter()
            .find(|s| s.contains("background_list"))
            .unwrap(),
    )
    .unwrap();
    app.run_slash("/tasks", &mut serve);
    let b: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(
        json!({"type": "result", "id": b["id"], "ok": true, "data": {"items": [
                bg_item("task:m1", "m1", "bg", "跑测试", "/w", "running")
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ▶1"));
    // a broken envelope lands: the previous cache survives
    app.frame(
        json!({"type": "result", "id": a["id"], "ok": true, "data": {"running": 1}}),
        &mut serve,
    );
    assert!(
        app.background_items.contains_key("task:m1"),
        "the bad envelope did not wipe the cache"
    );
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ▶1"));
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("background_list") && l.text.contains("items")),
        "the error names the reply shape: {:?}",
        app.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    // a show reply with no item object is a clear error, not "error: ?"
    app.key(KeyCode::Enter.into(), &mut serve);
    let show: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(
        json!({"type": "result", "id": show["id"], "ok": true, "data": {"note": "?"}}),
        &mut serve,
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("background_show") && !l.text.contains("error: ?")),
        "a clear protocol error: {:?}",
        app.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    assert!(app.viewer.is_none(), "nothing opened from the junk reply");
}

/// The selection clamps into the visible list whenever it shrinks (a stop under
/// the Running filter empties it), and the wheel clamps against the live list too,
/// not a stale stored index.
#[test]
fn bg_selection_shrinks_with_the_list_and_the_wheel_follows() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                bg_item("task:w1", "w1", "bg", "跑测试", "/w", "running"),
                bg_item("task:w2", "w2", "bg", "跑第二次", "/w", "running")
            ], "running": 2, "unread": 0}}),
        &mut serve,
    );
    assert!(app.background_manage);
    app.key(KeyCode::Char('f').into(), &mut serve);
    assert_eq!(app.background_filter, BgFilter::Running);
    app.background_sel = 1;
    // stop the last row: the Running list empties
    app.key(KeyCode::Char('s').into(), &mut serve);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_stop");
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true,
                "data": {"uid": "task:w2", "id": "w2", "kind": "bg", "title": "跑第二次",
                    "cwd": "/w", "status": "stopped", "startedAt": "2026-12-19T00:00:00Z",
                    "unread": false, "onComplete": "notify"}}),
        &mut serve,
    );
    assert_eq!(
        app.background_visible_uids(),
        vec!["task:w1"],
        "w2 left the Running filter"
    );
    assert_eq!(
        app.background_sel, 0,
        "the selection clamped into the shrunken list"
    );
    // the wheel-up at the top stays put — and a stale stored index must not sit
    // above the list either
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    assert_eq!(app.background_sel, 0);
}

/// The Background Center's history is navigated with the wheel and clicks only: the
/// wheel scrolls the window (never the selection, never the chat), a click picks a
/// row, and moving the mouse over rows changes nothing — rows sliding under a resting
/// pointer while wheeling can no longer steal the selection.
#[test]
fn bg_history_wheel_scrolls_the_window_and_hover_moves_nothing() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let items: Vec<Value> = (0..30)
        .map(|i| {
            bg_item(
                &format!("task:h{i:02}"),
                &format!("h{i:02}"),
                "bg",
                &format!("历史 {i:02}"),
                "/w",
                "done",
            )
        })
        .collect();
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
                "data": {"items": items, "running": 0, "unread": 0}}),
        &mut serve,
    );
    assert!(app.background_manage);
    let mut term = Terminal::new(TestBackend::new(100, 16)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let page = app.background_page;
    assert!(
        page >= 3 && page < 31,
        "history is a window: page {page} of 31 lines"
    );
    assert_eq!(app.background_scroll, 0);
    assert_eq!(app.background_sel, 0);

    // hover over a visible row does nothing
    let (rect, _) = app.background_rows[2];
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Moved,
        rect.x + 2,
        rect.y,
    );
    assert_eq!(app.background_sel, 0, "hover never moves the selection");

    // the wheel scrolls the window in place, leaving the selection and the chat alone
    let chat_before = app.scroll_back;
    mouse(&mut app, &mut serve, MouseEventKind::ScrollDown, 5, 5);
    assert_eq!(app.background_scroll, 3, "three lines per notch");
    assert_eq!(app.background_sel, 0, "the selection stays put");
    assert_eq!(
        app.scroll_back, chat_before,
        "the chat behind does not scroll"
    );
    term.draw(|f| app.draw(f)).unwrap();
    assert_eq!(
        app.background_rows[0].1, 2,
        "the window moved down three lines (its first item drew at line 3)"
    );

    // scrolling to the bottom clamps at the last page and stays reachable
    for _ in 0..20 {
        mouse(&mut app, &mut serve, MouseEventKind::ScrollDown, 5, 5);
    }
    let max_start = 31usize.saturating_sub(page);
    assert_eq!(app.background_scroll, max_start, "clamped at the bottom");
    term.draw(|f| app.draw(f)).unwrap();
    let screen = term.backend().to_string();
    assert!(
        screen.contains("历史 29"),
        "the newest-last row is reachable: {screen}"
    );
    // up stops at the top
    for _ in 0..20 {
        mouse(&mut app, &mut serve, MouseEventKind::ScrollUp, 5, 5);
    }
    assert_eq!(app.background_scroll, 0);
    term.draw(|f| app.draw(f)).unwrap();

    // a click still picks the clicked row
    let (rect, idx) = app.background_rows[1];
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        rect.x + 2,
        rect.y,
    );
    assert_eq!(app.background_sel, idx, "click picks the row");

    // keyboard navigation brings the selected row back into the window
    mouse(&mut app, &mut serve, MouseEventKind::ScrollDown, 5, 5);
    mouse(&mut app, &mut serve, MouseEventKind::ScrollDown, 5, 5);
    assert!(app.background_scroll > 0);
    let before = app.background_scroll;
    app.background_sel = 0;
    app.key(KeyCode::Down.into(), &mut serve);
    assert_eq!(app.background_sel, 1);
    assert!(
        app.background_scroll < before,
        "↑↓ scrolls the window back to the selection"
    );
    term.draw(|f| app.draw(f)).unwrap();
    assert!(
        app.background_rows.iter().any(|(_, i)| *i == 1),
        "the selected row is drawn again: {:?}",
        app.background_rows
    );
}

/// The unread badge speaks for the default panel: unread finished items outside
/// this directory wait for `d`, like the panel's unread section. Running counts
/// everywhere, because the panel never hides running either.
#[test]
fn bg_badge_counts_unread_like_the_default_panel_shows_it() {
    let mut app = App::new();
    app.serve_cwd = Some("/w".into());
    let mut here = bg_item("task:u1", "u1", "bg", "这里完成", "/w", "done");
    here["unread"] = json!(true);
    let mut there = bg_item("task:u2", "u2", "bg", "那里完成", "/other", "done");
    there["unread"] = json!(true);
    app.background_items.insert(
        "task:u1".into(),
        serde_json::from_value::<BgWorkItem>(here).unwrap(),
    );
    app.background_items.insert(
        "task:u2".into(),
        serde_json::from_value::<BgWorkItem>(there).unwrap(),
    );
    assert_eq!(
        app.background_badge_text().as_deref(),
        Some("BG ✓1"),
        "only this directory's unread finished item counts"
    );
    // `d` widens the panel; the badge keeps describing the default view
    app.background_all_dirs = true;
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✓1"));
    // no cwd known (early startup): every unread finished item counts
    app.serve_cwd = None;
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✓2"));
    // running ignores the directory filter in the panel, so it counts everywhere
    app.background_items.insert(
        "task:u3".into(),
        serde_json::from_value::<BgWorkItem>(bg_item(
            "task:u3",
            "u3",
            "bg",
            "那边在跑",
            "/other",
            "running",
        ))
        .unwrap(),
    );
    app.serve_cwd = Some("/w".into());
    assert_eq!(
        app.background_badge_text().as_deref(),
        Some("BG ▶1 · ✓1"),
        "a running item anywhere shows beside this directory's unread finish"
    );
}

/// The keyboard matches the row's buttons: `s` stops only a running row, `r`
/// reads only an unread one — a finished row has neither button.
#[test]
fn bg_keyboard_matches_the_row_buttons() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let mut k3 = bg_item("task:k3", "k3", "bg", "没看的完成", "/w", "done");
    k3["unread"] = json!(true);
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                bg_item("task:k1", "k1", "bg", "在跑", "/w", "running"),
                bg_item("task:k2", "k2", "bg", "看完的历史", "/w", "done"),
                k3
            ], "running": 1, "unread": 1}}),
        &mut serve,
    );
    // k2 is finished and already read: neither s nor r may fire on it
    let idx = app
        .background_visible_uids()
        .iter()
        .position(|u| u == "task:k2")
        .unwrap();
    app.background_sel = idx;
    serve.sent.clear();
    app.key(KeyCode::Char('s').into(), &mut serve);
    assert!(
        serve.sent.is_empty(),
        "s on a finished row sends nothing: {:?}",
        serve.sent
    );
    app.key(KeyCode::Char('r').into(), &mut serve);
    assert!(
        serve.sent.is_empty(),
        "r on an already-read row sends nothing: {:?}",
        serve.sent
    );
    let it = app.background_items.get("task:k2").unwrap();
    assert!(
        !app.background_row_actions(it)
            .iter()
            .any(|(_, a)| matches!(a, BgAction::Stop(_) | BgAction::MarkRead(_))),
        "the buttons agree with the keys"
    );
    // s still fires on the running row, r on the unread one
    let idx = app
        .background_visible_uids()
        .iter()
        .position(|u| u == "task:k1")
        .unwrap();
    app.background_sel = idx;
    app.key(KeyCode::Char('s').into(), &mut serve);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_stop");
    assert_eq!(req["uid"], "task:k1");
    let idx = app
        .background_visible_uids()
        .iter()
        .position(|u| u == "task:k3")
        .unwrap();
    app.background_sel = idx;
    app.key(KeyCode::Char('r').into(), &mut serve);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_mark_read");
    assert_eq!(req["uid"], "task:k3");
}

#[test]
fn the_bg_start_result_refreshes_the_list() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/bg 巡检", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
                "data": {"task": {"id": "n1", "status": "running"}}}),
        &mut serve,
    );
    let last: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        last["cmd"], "background_list",
        "the new task shows up without waiting for /tasks"
    );
}

#[test]
fn the_background_center_panel_has_three_sections_and_actions() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let mut unread = bg_item("task:d1", "d1", "bg", "写发布说明", "/w", "done");
    unread["unread"] = json!(true);
    unread["sessionId"] = json!("sess-9");
    let mut other = bg_item("task:d2", "d2", "bg", "别的目录的任务", "/other", "done");
    other["worktree"] = json!("/other");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                bg_item("task:d0", "d0", "bg", "跑测试", "/w", "running"),
                unread,
                other
            ], "running": 1, "unread": 1}}),
        &mut serve,
    );
    assert!(app.background_manage);
    // directory filter: the finished item of /other is history that stays hidden
    let uids = app.background_visible_uids();
    assert_eq!(uids, vec!["task:d0", "task:d1"], "running + unread of /w");
    let rows = app.background_panel_rows();
    assert!(
        matches!(&rows[0], BgPanelRow::Section(s) if s.contains("1")),
        "running section first: {rows:?}"
    );
    assert!(
        matches!(&rows[1], BgPanelRow::Item(u) if u == "task:d0"),
        "{rows:?}"
    );
    assert!(
        matches!(&rows[2], BgPanelRow::Section(s) if s.contains("1")),
        "unread finished next: {rows:?}"
    );
    assert_eq!(rows.len(), 4, "no history section yet: {rows:?}");

    // d asks for every directory: the request carries allDirs, the other item shows
    app.key(KeyCode::Char('d').into(), &mut serve);
    assert!(app.background_all_dirs);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_list");
    assert_eq!(req["allDirs"], true);
    assert_eq!(
        app.background_visible_uids(),
        vec!["task:d0", "task:d1", "task:d2"],
        "history now lists the other directory too"
    );
    let rows = app.background_panel_rows();
    assert_eq!(rows.len(), 6, "three sections, one item each: {rows:?}");
    assert!(
        matches!(&rows[4], BgPanelRow::Section(s) if s.contains("1")),
        "history last: {rows:?}"
    );

    // drawing builds the click targets: one per action, plus the row itself
    let mut term = Terminal::new(TestBackend::new(110, 30)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let screen: String = (0..30)
        .map(|y| {
            (0..110)
                .map(|x| term.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    // CJK glyphs take two cells: compare with the spaces collapsed out
    let tight = screen.replace(' ', "");
    assert!(tight.contains("──运行中(1)──"), "sections render: {screen}");
    assert!(tight.contains("──新的完成(1)──"), "{tight}");
    assert!(tight.contains("──历史(1)──"), "{tight}");
    assert!(tight.contains("跑测试"));
    assert!(tight.contains("写发布说明"));
    assert!(tight.contains("•"), "the unread item is dotted");
    assert!(tight.contains("[日志]"), "row buttons render");
    assert!(tight.contains("后台中心(3)"), "the rule names the center");
    let log = app
        .background_buttons
        .iter()
        .find(|(_, a)| matches!(a, BgAction::Log(u) if u == "task:d0"))
        .expect("a [日志] button on the running row");
    assert!(log.0.width > 0);
    assert!(
        app.background_buttons
            .iter()
            .any(|(_, a)| matches!(a, BgAction::Stop(u) if u == "task:d0")),
        "a running row can be stopped"
    );
    assert!(
        app.background_buttons
            .iter()
            .any(|(_, a)| matches!(a, BgAction::MarkRead(u) if u == "task:d1")),
        "an unread row can be marked read"
    );
    assert!(
        app.background_buttons
            .iter()
            .any(|(_, a)| matches!(a, BgAction::Session(u) if u == "task:d1")),
        "a row with a session can open it"
    );
    assert!(
        app.background_buttons
            .iter()
            .any(|(_, a)| matches!(a, BgAction::Worktree(u) if u == "task:d2")),
        "a row with a worktree can reveal it"
    );
    assert!(
        !app.background_buttons
            .iter()
            .any(|(_, a)| matches!(a, BgAction::Stop(u) if u == "task:d1")),
        "a finished row has no stop button"
    );
    assert_eq!(app.manage_title(), "后台中心 (3) · 全部 · 所有目录");
    assert!(app.modal_rect.is_none(), "a manager, not a modal");
}

#[test]
fn the_background_center_keys_filter_and_act() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let mut unread_fail = bg_item("task:e2", "e2", "bg", "失败的构建", "/w", "failed");
    unread_fail["unread"] = json!(true);
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                bg_item("task:e0", "e0", "bg", "跑测试", "/w", "running"),
                bg_item("task:e1", "e1", "bg", "已完成", "/w", "done"),
                unread_fail
            ], "running": 1, "unread": 1}}),
        &mut serve,
    );
    assert!(app.background_manage);
    assert_eq!(app.background_visible_uids().len(), 3);

    // f cycles all → running → failed → all
    app.key(KeyCode::Char('f').into(), &mut serve);
    assert_eq!(app.background_filter, BgFilter::Running);
    assert_eq!(
        app.background_visible_uids(),
        vec!["task:e0"],
        "only the running one"
    );
    app.key(KeyCode::Char('f').into(), &mut serve);
    assert_eq!(app.background_filter, BgFilter::Failed);
    assert_eq!(app.background_visible_uids(), vec!["task:e2"]);
    app.key(KeyCode::Char('f').into(), &mut serve);
    assert_eq!(app.background_filter, BgFilter::All);
    assert_eq!(app.background_visible_uids().len(), 3);

    // ↑↓ pick, enter opens the selected row's log (running, unread-failed, history)
    app.key(KeyCode::Down.into(), &mut serve);
    assert_eq!(app.background_sel, 1);
    app.key(KeyCode::Down.into(), &mut serve);
    assert_eq!(
        app.background_sel, 2,
        "the third visible row is the history one"
    );
    app.key(KeyCode::Enter.into(), &mut serve);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_show");
    assert_eq!(req["uid"], "task:e1");

    // the log reply opens the read-only viewer with the tail
    let id = req["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true,
                "data": {"uid": "task:e1", "id": "e1", "kind": "bg", "title": "已完成",
                    "cwd": "/w", "status": "done", "startedAt": "2026-12-19T00:00:00Z",
                    "unread": false, "onComplete": "notify", "log": "step 1\nstep 2"}}),
        &mut serve,
    );
    let v = app.viewer.as_ref().expect("the log viewer opened");
    assert!(v.read_only && v.text.contains("step 2"));

    // r marks the unread row read; the reply clears the marker locally
    app.viewer = None;
    app.background_sel = 1;
    app.key(KeyCode::Char('r').into(), &mut serve);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_mark_read");
    assert_eq!(req["uid"], "task:e2");
    let id = req["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true,
                "data": {"marked": ["task:e2"], "unread": 0}}),
        &mut serve,
    );
    assert!(
        !app.background_items["task:e2"].unread,
        "the marker cleared locally"
    );
    assert_eq!(
        app.background_badge_text().as_deref(),
        Some("BG ▶1"),
        "nothing unread any more — the running count stays"
    );

    // s stops the running row
    app.background_sel = 0;
    app.key(KeyCode::Char('s').into(), &mut serve);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_stop");
    assert_eq!(req["uid"], "task:e0");
    let id = req["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true,
                "data": {"uid": "task:e0", "id": "e0", "kind": "bg", "title": "跑测试",
                    "cwd": "/w", "status": "stopped", "startedAt": "2026-12-19T00:00:00Z",
                    "unread": false, "onComplete": "notify"}}),
        &mut serve,
    );
    assert!(app.background_items["task:e0"].status == BgStatus::Stopped);
    assert!(app.lines.iter().any(|l| l.text.contains("已停止后台项 e0")));

    // c on a row without a session says so instead of sending a broken request
    serve.sent.clear();
    app.key(KeyCode::Char('c').into(), &mut serve);
    assert!(
        app.lines.iter().any(|l| l.text.contains("没有关联会话")),
        "no session, no request: {:?}",
        serve.sent
    );
    assert!(
        serve.sent.is_empty(),
        "no command went out for a sessionless row: {:?}",
        serve.sent
    );

    // esc closes; a second esc reaches the interrupt path, not the manager
    app.key(KeyCode::Esc.into(), &mut serve);
    assert!(!app.background_manage);
    assert!(app.background_buttons.is_empty());
}

#[test]
fn the_background_center_buttons_are_clickable() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.nvim_preference = "builtin".into();
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let mut with_session = bg_item("task:f1", "f1", "bg", "写文档", "/w", "running");
    with_session["sessionId"] = json!("sess-77");
    let mut unread = bg_item("task:f2", "f2", "bg", "完成了的事", "/w", "done");
    unread["unread"] = json!(true);
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                with_session, unread
            ], "running": 1, "unread": 1}}),
        &mut serve,
    );
    let mut term = Terminal::new(TestBackend::new(110, 30)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();

    // click [会话] on the running row → /resume resolves the session first (the
    // plan's open-this-session surface), then the switch rides its answer
    let (rect, _) = app
        .background_buttons
        .iter()
        .find(|(_, a)| matches!(a, BgAction::Session(u) if u == "task:f1"))
        .cloned()
        .expect("the session button");
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x + 1,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "session_resolve");
    assert_eq!(req["session"], "sess-77");
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true, "data": {"id": "sess-77"}}),
        &mut serve,
    );
    assert_eq!(
        app.respawn.take(),
        Some(Some("sess-77".into())),
        "the resolve reply switches to the session; /back returns here"
    );

    // click [已读] on the unread row → background_mark_read
    term.draw(|f| app.draw(f)).unwrap();
    let (rect, _) = app
        .background_buttons
        .iter()
        .find(|(_, a)| matches!(a, BgAction::MarkRead(u) if u == "task:f2"))
        .cloned()
        .expect("the mark-read button");
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x + 1,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_mark_read");
    assert_eq!(req["uid"], "task:f2");

    // a click on a row's text only moves the ❯ — from a DIFFERENT selection, so
    // the move is observable; a click outside closes the manager
    term.draw(|f| app.draw(f)).unwrap();
    let (row_rect, row) = app.background_rows.last().cloned().unwrap();
    assert_ne!(
        app.background_sel, row,
        "the click must move the ❯ to prove it fired"
    );
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: row_rect.x + 2,
            row: row_rect.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    assert!(app.background_manage, "a row click is a pick, not a close");
    assert_eq!(app.background_sel, row);
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 2,
            row: 2,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    assert!(!app.background_manage, "a click outside closed the manager");
}

#[test]
fn the_background_center_suppresses_the_choices_panel_like_other_managers() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "?choice\n1. 甲\n2. 乙".into();
    app.commit_stream();
    assert!(app.choices.is_some() && !app.choices_collapsed);
    app.background_items.insert(
        "task:i1".into(),
        serde_json::from_value::<BgWorkItem>(json!({
            "uid": "task:i1", "id": "i1", "kind": "bg", "title": "跑测试", "cwd": "/w",
            "status": "running", "startedAt": "2026-12-19T00:00:00Z",
            "logFile": "/tmp/i1.log", "unread": false, "onComplete": "notify"
        }))
        .unwrap(),
    );
    app.background_items.insert(
        "task:i2".into(),
        serde_json::from_value::<BgWorkItem>(json!({
            "uid": "task:i2", "id": "i2", "kind": "bg", "title": "跑第二次", "cwd": "/w",
            "status": "running", "startedAt": "2026-12-19T00:01:00Z",
            "logFile": "/tmp/i2.log", "unread": false, "onComplete": "notify"
        }))
        .unwrap(),
    );
    app.background_manage = true;
    // the manager holds the keys: ↑↓ move its selection, enter opens the row's log —
    // none of that reaches the choices panel
    app.key(KeyCode::Down.into(), &mut serve);
    assert_eq!(app.background_sel, 1);
    assert_eq!(
        app.choices.as_ref().unwrap().sel,
        0,
        "the panel did not move"
    );
    // a lone option number + enter is likewise the manager's (its keys ran first):
    // the digit picks a row, enter opens its log, and the parked panel is untouched
    app.key(KeyCode::Char('1').into(), &mut serve);
    assert_eq!(
        app.background_sel, 0,
        "the manager took the digit as a row pick"
    );
    assert_eq!(
        app.choices.as_ref().unwrap().sel,
        0,
        "number+enter did not submit the panel"
    );
    app.key(KeyCode::Enter.into(), &mut serve);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_show", "enter acted on the row");
    assert_eq!(
        req["uid"], "task:i2",
        "the digit had picked the first visible row (newest first)"
    );
    assert!(app.choices.is_some(), "the question stays parked");
    // and a lone option number + enter is likewise the manager's (its keys ran first)
    // while the panel stays parked for when the manager closes
    assert!(app.choices.is_some(), "the question stays parked");
}

#[test]
fn only_one_manager_owns_the_box_and_background_takes_the_rule() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/todo 记一条", &mut serve);
    app.run_slash("/todo", &mut serve);
    assert!(app.todo_manage);
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "background_list");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                bg_item("task:g1", "g1", "bg", "跑测试", "/w", "running")
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert!(
        app.background_manage && !app.todo_manage,
        "the Background Center took the box's rule"
    );
}

#[test]
fn the_bg_button_on_the_rule_opens_the_center() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                bg_item("task:h1", "h1", "bg", "跑测试", "/w", "running"),
                bg_item("task:h2", "h2", "bg", "跑第二次", "/w", "running")
            ], "running": 2, "unread": 0}}),
        &mut serve,
    );
    app.background_manage = false; // the badge is what this test is about
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let (label, rect) = app
        .rule_label_areas
        .iter()
        .find(|(l, _)| *l == RuleLabel::Background)
        .cloned()
        .expect("the BG span is a clickable rule label");
    assert!(rect.width > 0, "with a real width: {rect:?}");
    let rule: String = (0..100u16)
        .map(|x| term.backend().buffer()[(x, rect.y)].symbol())
        .collect();
    assert!(rule.contains("BG ▶2"), "the running count shows: {rule}");
    // CJK glyphs take two cells: compare on the space-collapsed rule
    let tight = rule.replace(' ', "");
    let bg_at = tight.find("BG▶2").expect("BG ▶2 in the rule");
    let next_at = tight.find("下一步").expect("下一步 in the rule");
    assert!(bg_at < next_at, "the BG span sits before 下一步: {tight}");
    assert_eq!(label, RuleLabel::Background);
    // clicking it opens the Background Center
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x + 1,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_list");
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true, "data": {"items": [
                bg_item("task:h1", "h1", "bg", "跑测试", "/w", "running")
            ], "running": 1, "unread": 0}}),
        &mut serve,
    );
    assert!(app.background_manage, "the click opened the center");
    // busy rule: the BG span rides before the rotating tip too (the center closed again
    // so the work rule is back on the input box's top row)
    app.background_manage = false;
    app.busy = true;
    app.turn_started = Some(std::time::Instant::now() - std::time::Duration::from_secs(40));
    term.draw(|f| app.draw(f)).unwrap();
    let rule: String = (0..100u16)
        .map(|x| term.backend().buffer()[(x, app.input_area.y)].symbol())
        .collect();
    assert!(
        rule.contains("BG ▶1"),
        "busy rule carries the badge: {rule}"
    );
}

/// A started frame lands in the cache and raises the running badge at once — no
/// prompt is sent and a start is not a chat notice.
#[test]
fn bg_started_frame_shows_in_the_badge_without_a_prompt() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let mut started = bg_item("task:t8a", "t8a", "bg", "后台巡检", "/w", "running");
    started["sessionId"] = json!("sess-8");
    app.frame(
        json!({"type": "background", "event": "started", "item": started,
                "pendingReconcile": false}),
        &mut serve,
    );
    let it = app
        .background_items
        .get("task:t8a")
        .expect("the item is cached");
    assert_eq!(it.status, BgStatus::Running);
    assert!(!it.unread, "a running item is never unread");
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ▶1"));
    assert!(
        serve.sent.is_empty(),
        "no prompt went out for a frame: {:?}",
        serve.sent
    );
    assert!(
        !app.lines.iter().any(|l| l.text.contains("t8a")),
        "a start is not a chat notice: {:?}",
        app.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
}

/// A finished frame for an item this session saw running updates it, takes serve's
/// `unread` answer on the frame's item (`true` here: a `notify` completion), raises
/// `BG ✓1` and appends exactly one ✓/✗ notice — still without a prompt and without
/// waiting for model reconciliation (`pendingReconcile` only rides the frame).
#[test]
fn bg_finished_frame_marks_a_live_item_unread_and_announces_once() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    app.frame(
        json!({"type": "background", "event": "started",
                "item": bg_item("task:t8b", "t8b", "bg", "补完发布说明", "/w", "running"),
                "pendingReconcile": true}),
        &mut serve,
    );
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ▶1"));
    let mut fin = bg_item("task:t8b", "t8b", "bg", "补完发布说明", "/w", "done");
    fin["unread"] = json!(true);
    app.frame(
        json!({"type": "background", "event": "finished", "item": fin,
                "pendingReconcile": true}),
        &mut serve,
    );
    let it = app.background_items.get("task:t8b").expect("item kept");
    assert_eq!(it.status, BgStatus::Done);
    assert!(it.unread, "a serve-stamped unread finish is unread");
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✓1"));
    let notices: Vec<_> = app
        .lines
        .iter()
        .filter(|l| l.text.contains("t8b"))
        .collect();
    assert_eq!(
        notices.len(),
        1,
        "one notice: {:?}",
        notices.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    let text = &notices[0].text;
    assert!(text.starts_with('✓'), "done gets ✓: {text}");
    assert!(
        text.contains("t8b") && text.contains("补完发布说明"),
        "id + title: {text}"
    );
    assert!(
        serve.sent.is_empty(),
        "no prompt and no reconcile request for a finished frame: {:?}",
        serve.sent
    );

    // a failed finish gets ✗ the same way (serve stamps failures unread), and the
    // running count shows beside the unread result instead of replacing it:
    // `BG ▶1 · ✓1` while it runs, then `BG ✗1 · ✓1`
    app.frame(
        json!({"type": "background", "event": "started",
                "item": bg_item("task:t8f", "t8f", "bg", "部署预发", "/w", "running")}),
        &mut serve,
    );
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ▶1 · ✓1"));
    let mut failed_fin = bg_item("task:t8f", "t8f", "bg", "部署预发", "/w", "failed");
    failed_fin["unread"] = json!(true);
    app.frame(
        json!({"type": "background", "event": "finished", "item": failed_fin}),
        &mut serve,
    );
    let failed: Vec<_> = app
        .lines
        .iter()
        .filter(|l| l.text.contains("t8f"))
        .collect();
    assert_eq!(failed.len(), 1, "one notice");
    assert!(
        failed[0].text.starts_with('✗'),
        "failed gets ✗: {}",
        failed[0].text
    );
    assert!(failed[0].text.contains("部署预发"));
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✗1 · ✓1"));
    assert!(serve.sent.is_empty());
}

#[test]
fn bg_command_notice_collapses_and_opens_by_click_or_ctrl_o() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push_user("build");
    app.density = 2;
    let command = "cd /tmp && set -euo pipefail\ncargo test --locked\necho finished";
    for (event, status) in [("started", "running"), ("finished", "done")] {
        app.frame(
            json!({"type":"background", "event":event,
                "item":bg_item("process:125:1", "p125", "process", command, "/w", status)}),
            &mut serve,
        );
    }
    assert_eq!(app.lines.iter().filter(|l| l.notice).count(), 1);
    let mut term = Terminal::new(TestBackend::new(66, 18)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let lines = app.chat_lines();
    assert!(!lines.iter().any(|l| l.text.contains("cargo test")));
    let row = app
        .chat_rows
        .iter()
        .position(|r| lines[r.line].text.contains("p125"))
        .unwrap() as u16;
    app.chat_press(row, 4);
    app.chat_release(0, row, 4);
    assert!(
        app.viewer
            .as_ref()
            .expect("one click opens the command")
            .text
            .contains(command)
    );
    app.viewer = None;
    ctrl_key(&mut app, 'o', &mut serve);
    assert!(app.viewer.as_ref().unwrap().text.contains(command));
    ctrl_key(&mut app, 'o', &mut serve);
    assert!(app.viewer.is_none());
    let mut narrow = Terminal::new(TestBackend::new(34, 18)).unwrap();
    narrow.draw(|f| app.draw(f)).unwrap();
    let lines = app.chat_lines();
    let notice = lines.iter().position(|l| l.notice).unwrap();
    assert_eq!(app.chat_rows.iter().filter(|r| r.line == notice).count(), 1);
}

/// A live finish serve stamped read (a done `continue` result, a task worker, a stop)
/// stays in History: the frame updates the cache and appends its ✓/✗ notice, but never
/// raises an unread marker or the `BG ✓n` badge — the TUI does not invent a second rule.
#[test]
fn bg_quiet_finish_stays_in_history_without_a_badge() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    app.frame(
        json!({"type": "background", "event": "started",
                "item": bg_item("process:7:700", "p7", "process", "npm test", "/w", "running")}),
        &mut serve,
    );
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ▶1"));
    app.frame(
        json!({"type": "background", "event": "finished",
                "item": bg_item("process:7:700", "p7", "process", "npm test", "/w", "done")}),
        &mut serve,
    );
    let it = app
        .background_items
        .get("process:7:700")
        .expect("item kept");
    assert_eq!(it.status, BgStatus::Done);
    assert!(!it.unread, "serve stamped the frame read: no unread");
    assert_eq!(
        app.background_badge_text(),
        None,
        "no badge after the quiet finish"
    );
    assert_eq!(
        app.lines.iter().filter(|l| l.text.contains("p7")).count(),
        1,
        "the one ✓ notice still lands"
    );
    // panel rows: nothing in the unread section, the row sits in History
    let rows = app.background_panel_rows();
    assert!(
        rows.iter()
            .any(|r| matches!(r, BgPanelRow::Section(s) if s.starts_with("历史"))),
        "the quiet finish sorts into History"
    );
    assert!(serve.sent.is_empty());
}

/// A repeated finished frame for the same uid never appends a second notice and never
/// re-marks an item unread after the user read it.
#[test]
fn bg_duplicate_finished_frame_is_quiet() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    let started = bg_item("task:t8d", "t8d", "bg", "重复帧检查", "/w", "running");
    let mut finished = bg_item("task:t8d", "t8d", "bg", "重复帧检查", "/w", "done");
    finished["unread"] = json!(true);
    app.frame(
        json!({"type": "background", "event": "started", "item": started}),
        &mut serve,
    );
    app.frame(
        json!({"type": "background", "event": "finished", "item": finished.clone()}),
        &mut serve,
    );
    let notices = |app: &App| app.lines.iter().filter(|l| l.text.contains("t8d")).count();
    assert_eq!(notices(&app), 1);
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✓1"));
    // the duplicate frame leaves one notice and the unread mark as they were
    app.frame(
        json!({"type": "background", "event": "finished", "item": finished.clone()}),
        &mut serve,
    );
    assert_eq!(notices(&app), 1, "no double notice");
    assert!(app.background_items["task:t8d"].unread);
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✓1"));
    // mark read, then a stray duplicate frame: it must not re-mark the item unread
    app.background_manage = true;
    app.key(KeyCode::Char('r').into(), &mut serve);
    assert!(!app.background_items["task:t8d"].unread);
    assert_eq!(app.background_badge_text(), None);
    app.frame(
        json!({"type": "background", "event": "finished", "item": finished}),
        &mut serve,
    );
    assert!(
        !app.background_items["task:t8d"].unread,
        "a read item stays read on a repeated frame"
    );
    assert_eq!(app.background_badge_text(), None);
    assert_eq!(notices(&app), 1);
}

/// A finished frame for an item never seen running (old history at startup) updates
/// the cache quietly: no unread mark, no ✓ badge, no notice.
#[test]
fn bg_finished_frame_for_old_history_stays_quiet() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    app.frame(
        json!({"type": "background", "event": "finished",
                "item": bg_item("task:t8h", "t8h", "bg", "上次的完成", "/w", "done")}),
        &mut serve,
    );
    let it = app
        .background_items
        .get("task:t8h")
        .expect("the history item is cached");
    assert_eq!(it.status, BgStatus::Done);
    assert!(!it.unread, "old history is not unread");
    assert_eq!(
        app.background_badge_text(),
        None,
        "no ✓ badge for old history"
    );
    assert!(
        !app.lines.iter().any(|l| l.text.contains("t8h")),
        "no notice for old history: {:?}",
        app.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    assert!(serve.sent.is_empty());

    // an item the cache already knew as Running IS a live finish, and the frame's own
    // serve-stamped `unread: true` makes it unread
    app.background_items.insert(
        "task:t8r".into(),
        serde_json::from_value::<BgWorkItem>(bg_item(
            "task:t8r",
            "t8r",
            "bg",
            "缓存里的在跑",
            "/w",
            "running",
        ))
        .unwrap(),
    );
    let mut fin = bg_item("task:t8r", "t8r", "bg", "缓存里的在跑", "/w", "done");
    fin["unread"] = json!(true);
    app.frame(
        json!({"type": "background", "event": "finished", "item": fin}),
        &mut serve,
    );
    assert!(
        app.background_items["task:t8r"].unread,
        "a finish of a known-running item takes serve's unread answer"
    );
    assert_eq!(
        app.lines.iter().filter(|l| l.text.contains("t8r")).count(),
        1
    );
    assert!(serve.sent.is_empty());
}

/// A `background_list` reply may carry serve's persisted unread:true for an item before
/// its `finished` frame lands: the frame must not clear that marker (the list reply
/// replaced the cache with a Done row, so `was_live` is false and only the existing
/// marker saves it).
#[test]
fn bg_list_unread_survives_a_late_finished_frame() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    app.run_slash("/tasks", &mut serve);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    let mut done = bg_item(
        "process:42:1000",
        "p1",
        "process",
        "tail -f x",
        "/w",
        "done",
    );
    done["unread"] = json!(true);
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true,
                "data": {"items": [done], "running": 0, "unread": 1}}),
        &mut serve,
    );
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✓1"));
    app.frame(
        json!({"type": "background", "event": "finished",
                "item": bg_item("process:42:1000", "p1", "process", "tail -f x", "/w", "done")}),
        &mut serve,
    );
    assert!(
        app.background_items["process:42:1000"].unread,
        "the serve-persisted marker must not be cleared by the late frame"
    );
    assert_eq!(
        app.background_badge_text().as_deref(),
        Some("BG ✓1"),
        "the badge keeps the unread count"
    );
}

/// One completion notice per item: the serve still sends its own richer chat notice for
/// `/subagent` and `task` workers, so the frame notice is only for the kinds that have
/// none (shell process, `/bg`). A done subagent's summary is written back into the
/// session, so serve stamps it read: no unread marker, no badge — History only.
#[test]
fn bg_subagent_finish_leaves_the_rich_notice_to_serve() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    app.frame(
        json!({"type": "background", "event": "started",
                "item": bg_item("task:sub1", "sub1", "subagent", "查一下", "/w", "running")}),
        &mut serve,
    );
    app.frame(
        json!({"type": "background", "event": "finished",
                "item": bg_item("task:sub1", "sub1", "subagent", "查一下", "/w", "done")}),
        &mut serve,
    );
    assert!(
        !app.background_items["task:sub1"].unread,
        "a done subagent goes straight to History"
    );
    assert_eq!(app.background_badge_text(), None);
    assert!(
        !app.lines.iter().any(|l| l.text.contains("sub1")),
        "no second notice: {:?}",
        app.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
}

/// The row 已读 action clears the marker locally and on the badge at once and sends
/// `background_mark_read` with the uid.
#[test]
fn bg_mark_read_row_clears_the_badge_and_sends_the_uid() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    app.frame(
        json!({"type": "background", "event": "started",
                "item": bg_item("task:t8m", "t8m", "bg", "看完就消", "/w", "running")}),
        &mut serve,
    );
    let mut fin = bg_item("task:t8m", "t8m", "bg", "看完就消", "/w", "done");
    fin["unread"] = json!(true);
    app.frame(
        json!({"type": "background", "event": "finished", "item": fin}),
        &mut serve,
    );
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✓1"));
    assert!(serve.sent.is_empty());
    // the unread row is the only one; `r` is the row's 已读 action
    app.background_manage = true;
    app.background_sel = 0;
    app.key(KeyCode::Char('r').into(), &mut serve);
    assert!(
        !app.background_items["task:t8m"].unread,
        "cleared locally at once"
    );
    assert_eq!(app.background_badge_text(), None, "the badge drops at once");
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_mark_read");
    assert_eq!(req["uid"], "task:t8m");
    // the reply confirms; the state stays cleared
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true,
                "data": {"marked": ["task:t8m"], "unread": 0}}),
        &mut serve,
    );
    assert!(!app.background_items["task:t8m"].unread);
    assert_eq!(app.background_badge_text(), None);
}

/// The persisted serve state is the source of truth across a cache refresh: a live
/// finish shows `BG ✓1` at once, a `background_list` reply whose item carries serve's
/// `unread: true` keeps the badge (it does not clobber the local mark), and after
/// mark-read the next reply with `unread: false` clears it.
#[test]
fn bg_list_refresh_keeps_serve_unread_and_mark_read_clears_it() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    app.frame(
        json!({"type": "background", "event": "started",
                "item": bg_item("task:t8s", "t8s", "bg", "源是真值", "/w", "running")}),
        &mut serve,
    );
    let mut fin = bg_item("task:t8s", "t8s", "bg", "源是真值", "/w", "done");
    fin["unread"] = json!(true);
    app.frame(
        json!({"type": "background", "event": "finished", "item": fin}),
        &mut serve,
    );
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✓1"));

    // a cache refresh (as `d`, /tasks or a new /bg would trigger): serve now persists
    // unread for the live finish, so the reply carries unread:true and the badge stays
    app.request_background_list(&mut serve, false);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_list");
    let mut listed = bg_item("task:t8s", "t8s", "bg", "源是真值", "/w", "done");
    listed["unread"] = json!(true);
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true,
                "data": {"items": [listed], "running": 0, "unread": 1}}),
        &mut serve,
    );
    assert!(
        app.background_items["task:t8s"].unread,
        "the refresh keeps the serve-side unread marker"
    );
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✓1"));

    // mark read: the reply confirms nothing is unread; a following refresh with
    // unread:false clears the badge
    app.background_manage = true;
    app.background_sel = 0;
    app.key(KeyCode::Char('r').into(), &mut serve);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_mark_read");
    assert_eq!(req["uid"], "task:t8s");
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true,
                "data": {"marked": ["task:t8s"], "unread": 0}}),
        &mut serve,
    );
    assert_eq!(app.background_badge_text(), None);

    app.request_background_list(&mut serve, false);
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    let cleared = bg_item("task:t8s", "t8s", "bg", "源是真值", "/w", "done");
    app.frame(
        json!({"type": "result", "id": req["id"], "ok": true,
                "data": {"items": [cleared], "running": 0, "unread": 0}}),
        &mut serve,
    );
    assert!(!app.background_items["task:t8s"].unread);
    assert_eq!(app.background_badge_text(), None);
}

/// Malformed background frames are ignored: the cache, the badge and the chat stay as
/// they were and nothing panics.
#[test]
fn bg_malformed_frame_is_ignored() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let lines_before = app.lines.len();
    for bad in [
        json!({"type": "background"}),
        json!({"type": "background", "event": "started"}),
        json!({"type": "background", "event": "finished", "item": null}),
        json!({"type": "background", "event": "finished", "item": "nope"}),
        json!({"type": "background", "event": "finished", "item": {"uid": "task:x"}}),
        json!({"type": "background", "event": "started",
                "item": {"uid": "task:y", "kind": "bogus", "status": "weird"}}),
        json!({"type": "background", "event": "finished",
                "item": {"uid": "", "id": "z", "kind": "bg", "title": "没有 uid", "cwd": "/w",
                    "status": "done", "startedAt": "2026-12-19T00:00:00Z", "unread": false,
                    "onComplete": "notify"}}),
        json!({"type": "background", "event": "sideways",
                "item": bg_item("task:q", "q", "bg", "怪事件", "/w", "running")}),
    ] {
        app.frame(bad, &mut serve);
    }
    assert!(
        app.background_items.is_empty(),
        "{:?}",
        app.background_items.keys().collect::<Vec<_>>()
    );
    assert_eq!(app.background_badge_text(), None);
    assert_eq!(app.lines.len(), lines_before, "no notice from a bad frame");
    assert!(serve.sent.is_empty());
}

#[test]
#[ignore = "writes local UI screenshot aids under /tmp/tango-shots"]
fn background_center_panel_screenshot() {
    use ratatui::{Terminal, backend::TestBackend};

    // the capture aid: one full-frame draw, one HTML file per state. The committed
    // tests assert the Ratatui buffer; this only renders what the buffer looks like.
    let shot = |name: &str, app: &mut App| {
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
        std::fs::write(format!("/tmp/tango-shots/{name}.html"), html).unwrap();
    };

    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push_user("Run the release checks");
    let command = "cd /tmp/release && set -euo pipefail\ncargo test --locked --workspace\ncargo build --release";
    for (event, status) in [("started", "running"), ("finished", "done")] {
        app.frame(
            json!({"type":"background", "event":event,
                "item":bg_item("process:125:1", "p125", "process", command, "/w", status)}),
            &mut serve,
        );
    }
    shot("bg-command-folded", &mut app);
    ctrl_key(&mut app, 'o', &mut serve);
    shot("bg-command-expanded", &mut app);

    // empty: the panel is open and nothing is in it
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    app.frame(
            json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [], "running": 0, "unread": 0}}),
            &mut serve,
        );
    assert!(app.background_manage);
    shot("background-center-empty", &mut app);

    // running: two live rows
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    app.frame(
            json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                bg_item("task:s1", "s1", "bg", "跑 cargo test 全量回归", "/w", "running"),
                bg_item("process:7712:1766100000", "7712", "process", "aria2c weights.tar", "/w", "running")
            ], "running": 2, "unread": 0}}),
            &mut serve,
        );
    assert!(app.background_manage);
    shot("background-center-running", &mut app);

    // resources: services, watchers and persistent run alongside jobs — the badge
    // counts jobs only, the panel shows all five and offers Stop on each
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    app.frame(
            json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                bg_item("task:job1", "job1", "bg", "build", "/w", "running"),
                bg_item("process:1:1", "1", "process", "test", "/w", "running"),
                bg_item_with_resource("process:svc:1", "svc", "process", "dev server", "/w", "running", "service"),
                bg_item_with_resource("process:watch:1", "watch", "process", "watcher", "/w", "running", "watcher"),
                bg_item_with_resource("process:db:1", "db", "process", "database", "/w", "running", "persistent")
            ], "running": 5, "unread": 0}}),
            &mut serve,
        );
    assert!(app.background_manage);
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ▶2"));
    assert_eq!(app.background_visible_uids().len(), 5);
    shot("background-center-resources", &mut app);

    // unread: one live completion nobody has looked at, driven through the real
    // frame path — `started` then `finished` — not a hand-inserted done row
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
                "data": {"items": [], "running": 0, "unread": 0}}),
        &mut serve,
    );
    let mut started = bg_item("task:s2", "s2", "bg", "把发布说明补完", "/w", "running");
    started["sessionId"] = json!("a1b2c3d4e5f67890");
    app.frame(
        json!({"type": "background", "event": "started", "item": started,
                "pendingReconcile": false}),
        &mut serve,
    );
    let mut finished = bg_item("task:s2", "s2", "bg", "把发布说明补完", "/w", "done");
    finished["sessionId"] = json!("a1b2c3d4e5f67890");
    finished["unread"] = json!(true); // serve marks unhandled notify completions unread
    finished["endedAt"] = json!("2026-12-19T00:05:00Z");
    app.frame(
        json!({"type": "background", "event": "finished", "item": finished,
                "pendingReconcile": false}),
        &mut serve,
    );
    assert!(app.background_manage);
    assert_eq!(app.background_badge_text().as_deref(), Some("BG ✓1"));
    assert!(app.background_items["task:s2"].unread);
    shot("background-center-unread", &mut app);

    // history: finished rows from before (one of them from another directory)
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let mut history = bg_item("task:s4", "s4", "bg", "整理依赖", "/w", "done");
    history["worktree"] = json!("/w/bg-s4");
    let mut failed = bg_item("task:s3", "s3", "bg", "跑 e2e 验收", "/w", "failed");
    failed["endedAt"] = json!("2026-12-18T23:30:00Z");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"items": [
                history,
                failed,
                bg_item("task:s5", "s5", "bg", "上周的索引", "/other", "stopped")
            ], "running": 0, "unread": 0}}),
        &mut serve,
    );
    assert!(app.background_manage);
    app.background_all_dirs = true;
    shot("background-center-history", &mut app);

    // automatic reconciliation: a completion notice, the running count in the badge,
    // and the visible "processing background results" state (no extra prompt typed)
    let mut app = bg_armed_app();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    live_finish(&mut app, &mut serve, "process:a", true);
    let mut running = bg_item("task:r1", "r1", "bg", "全量回归测试", "/w", "running");
    running["onComplete"] = json!("continue");
    app.frame(
        json!({"type": "background", "event": "started", "item": running,
                "pendingReconcile": false}),
        &mut serve,
    );
    app.handle(Event::Tick, &mut serve);
    assert!(app.busy);
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("正在处理") || l.text.contains("Processing"))
    );
    shot("background-center-reconcile", &mut app);
    let id = app.background_reconcile_id.unwrap();
    app.frame(json!({"type":"result","id":id,"ok":true,"data":{
        "started":true,"completed":true,"batch":["process:a"]
    }}), &mut serve);
    shot("background-result-summary", &mut app);
    app.toast("已复制助手回复");
    shot("copy-toast-centred", &mut app);
}

#[test]
fn agents_show_and_set() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/agents", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "agents_show");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
                "data": {"roles": {"subagent": "mock/flash"}, "driver": "mock/mock"}}),
        &mut serve,
    );
    let v = app.viewer.as_ref().unwrap();
    assert!(v.text.contains("mock/flash"));
    assert!(v.text.contains("driver"));

    app.run_slash("/agents subagent mock/flash", &mut serve);
    let sent2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent2["cmd"], "agents_set");
    assert_eq!(sent2["role"], "subagent");
    assert_eq!(sent2["model"], "mock/flash");
}
