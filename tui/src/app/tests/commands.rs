use super::*;

#[test]
/// `/todo rm <num>` drops that row by number. The other actions *use* a row (work it,
/// answer it, expand it), so before this there was no way to get rid of one except marking
/// a note done — which is a lie for a row you simply do not want.
#[test]
fn todo_rm_drops_the_numbered_row_and_saves() {
    let dir = std::env::temp_dir().join(format!(
        "tango-todo-rm-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.notes_home = Some(dir.clone());
    app.run_slash("/todo 第一条", &mut serve);
    app.run_slash("/todo 第二条", &mut serve);
    app.run_slash("/todo 第三条", &mut serve);
    assert_eq!(app.todos.len(), 3);

    app.run_slash("/todo rm 2", &mut serve);
    assert_eq!(app.todos.len(), 2, "one row gone");
    let texts: Vec<String> = app
        .todos
        .iter()
        .filter_map(|t| match &t.kind {
            TodoKind::Note { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        texts,
        vec!["第一条", "第三条"],
        "the SECOND one went: {texts:?}"
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("第二条") && l.text.contains("已移出")),
        "and the chat says which one"
    );
    // the file follows: a reload sees two notes
    let saved = std::fs::read_to_string(app.notes_file().unwrap()).unwrap();
    assert!(
        !saved.contains("第二条"),
        "the removed note is gone from the file: {saved}"
    );
    assert!(saved.contains("第一条") && saved.contains("第三条"));

    // out-of-range and malformed are refused, not panics, and change nothing
    let before = app.todos.len();
    for bad in ["/todo rm 0", "/todo rm 9", "/todo rm", "/todo rm x"] {
        app.run_slash(bad, &mut serve);
        assert_eq!(app.todos.len(), before, "{bad} changed the list");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Removing a model row works too — a `?choice`, a `?suggest` or a heuristic question is
/// not a note, and `x` ([完成]) only ever handled notes.
#[test]
fn todo_rm_drops_a_model_row_as_well_as_a_note() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.todos.push(TodoItem {
        kind: TodoKind::Suggest {
            text: "换掉这个索引".into(),
        },
    });
    app.todos.push(TodoItem::note("我自己的笔记"));
    assert_eq!(app.todos.len(), 2);
    app.run_slash("/todo rm 1", &mut serve);
    assert_eq!(app.todos.len(), 1, "the suggestion went");
    assert!(matches!(&app.todos[0].kind, TodoKind::Note { text, .. } if text == "我自己的笔记"));
}

/// `rm` must not shadow a plain number: `/todo 2` still *works* row 2.
#[test]
fn todo_rm_does_not_break_the_plain_number_form() {
    let dir = std::env::temp_dir().join(format!(
        "tango-todo-num-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.notes_home = Some(dir.clone());
    app.run_slash("/todo 只此一条", &mut serve);
    app.run_slash("/todo 1", &mut serve);
    assert_eq!(app.todos.len(), 1, "working a row does not remove it");
    assert!(app.working_todo.is_some(), "and it is being worked");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_full_access_acknowledgement_is_inside_the_input_box() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.full_access = Some(false);
    let mut t = Terminal::new(TestBackend::new(110, 28)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let lines_before = app.lines.len();
    // no scrim: the conversation stays readable while you read the risks
    assert!(app.modal_rect.is_none(), "not a modal");
    // the ack is the top of the input box: its rows end where the input's begin
    let box_top = app.ack_area.y;
    assert!(
        box_top > 0 && app.ack_area.height >= 9,
        "{:?}",
        app.ack_area
    );
    let rule: String = (0..110u16)
        .map(|x| t.backend().buffer()[(x, box_top)].symbol().to_string())
        .collect();
    assert!(
        rule.contains('╭') && rule.replace(' ', "").contains("⚠要启用完全放行吗？"),
        "the title is on the rule: {rule}"
    );
    // the checkbox and 启用 are hit targets inside the box, above the input rows
    assert_eq!(
        app.full_access_buttons.len(),
        2,
        "{:?}",
        app.full_access_buttons
    );
    for (r, _) in &app.full_access_buttons {
        assert!(*r != Rect::default(), "{r:?}");
        // the box's last content row is the one the input's own rows begin on
        assert!(
            r.y <= app.input_area.y,
            "inside the box: {r:?} vs {:?}",
            app.input_area
        );
        assert!(r.y >= box_top, "inside the box: {r:?}");
    }
    let rows: Vec<String> = (0..28u16)
        .map(|y| {
            (0..110u16)
                .map(|x| t.backend().buffer()[(x, y)].symbol().to_string())
                .collect()
        })
        .collect();
    let screen = rows.join("\n").replace(' ', "");
    assert!(
        screen.contains("我已了解风险"),
        "the checkbox is inside: {screen}"
    );
    assert!(
        screen.contains("启用"),
        "and the enable button too: {screen}"
    );
    // space ticks it; the rule then names enter as the next step
    app.key(KeyCode::Char(' ').into(), &mut serve);
    assert_eq!(app.full_access, Some(true));
    t.draw(|f| app.draw(f)).unwrap();
    let rows: Vec<String> = (0..28u16)
        .map(|y| {
            (0..110u16)
                .map(|x| t.backend().buffer()[(x, y)].symbol().to_string())
                .collect()
        })
        .collect();
    assert!(
        rows.join("\n").replace(' ', "").contains("enter确认启用"),
        "the rule says what is next"
    );
    assert_eq!(
        app.lines.len(),
        lines_before,
        "nothing was added to the transcript"
    );
}

#[test]
fn every_picker_opens_inside_the_input_box() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.mode = "auto".into();
    app.model = "apikeyfan/claude-opus-5-5".into();
    let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();

    for (cmd, title) in [("/mode", "执行授权"), ("/theme", "选择主题")] {
        app.picker = None;
        app.run_slash(cmd, &mut serve);
        t.draw(|f| app.draw(f)).unwrap();
        let pop = app.picker_area;
        assert!(pop.height >= 4, "{cmd}: {pop:?}");
        assert_eq!(pop.x, 0, "{cmd}: the box spans the terminal");
        assert_eq!(pop.width, 100, "{cmd}: {pop:?}");
        // it is the top of the input box: the row under it is the box's own
        assert_eq!(
            pop.y + pop.height,
            app.input_area.y,
            "{cmd}: {pop:?} vs {:?}",
            app.input_area
        );
        // the title sits on the box's rule, where the work text otherwise is
        let rule: String = (0..100u16)
            .map(|x| t.backend().buffer()[(x, pop.y)].symbol().to_string())
            .collect();
        assert!(
            rule.replace(' ', "").contains(title),
            "{cmd}: the rule carries the title: {rule}"
        );
        assert!(rule.contains('╭'), "{cmd}: the box starts here: {rule}");
        // no scrim: the conversation stays readable
        assert!(app.modal_rect.is_none(), "{cmd}: not a modal");
    }

    // the model picker (filterable) shows its query row and its items in the box too
    app.picker = None;
    app.run_slash("/model", &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(
            json!({"type":"result","id":sent["id"],"ok":true,"data":{"current":"apikeyfan/claude-opus-5-5","models":[
                {"id":"zhipu-plan/glm-5.4","platform":"zhipu","keyed":true},
                {"id":"apikeyfan/claude-opus-5-5","platform":"apikeyfan","keyed":true}
            ]}}),
            &mut serve,
        );
    t.draw(|f| app.draw(f)).unwrap();
    let pop = app.picker_area;
    assert_eq!(
        pop.y + pop.height,
        app.input_area.y,
        "model picker: {pop:?}"
    );
    assert!(app.modal_rect.is_none());
    let rows: Vec<String> = (pop.y..pop.y + pop.height)
        .map(|y| {
            (0..100u16)
                .map(|x| t.backend().buffer()[(x, y)].symbol().to_string())
                .collect()
        })
        .collect();
    let screen = rows.join("\n").replace(' ', "");
    assert!(
        screen.contains("搜索:"),
        "the query row is inside: {screen}"
    );
    assert!(screen.contains("glm-5.4"), "the items too: {screen}");
}

#[test]
fn name_command_renames_current_session_and_shows_in_status() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.session_full = "cur-1234-abcd".into();
    app.run_slash("/name 修复气泡的会话", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "rename");
    assert_eq!(sent["name"], "修复气泡的会话");
    assert!(
        app.lines.iter().any(|l| l.text.contains("已重命名")),
        "chat confirms the rename"
    );
    // the status bar carries the name once set (hello's sessionName updates it too)
    app.session_name = "修复气泡的会话".into();
    assert!(app.status_segments_text().contains("修复气泡的会话"));
    // bare /name shows the current name instead of renaming
    let before = serve.sent.len();
    app.run_slash("/name", &mut serve);
    assert_eq!(serve.sent.len(), before, "bare /name sends nothing");
    assert!(app.lines.iter().any(|l| l.text.contains("修复气泡的会话")));
}

#[test]
fn plain_resume_picker_is_unaffected_by_a_finished_transfer_pick() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/resume", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"sessions": [
                {"id": "me-1", "createdAt": "x", "messages": 1, "cwd": "/w", "name": "", "current": true}
            ]}}),
            &mut serve,
        );
    assert_eq!(app.picker.as_ref().unwrap().kind, PickerKind::Session);
}

#[test]
fn history_renders_handoff_and_takeover_briefs_in_place() {
    let mut app = App::new();
    app.load_history(&json!({
        "items": [
            {"kind": "user", "text": "first"},
            {"kind": "handoff", "via": "handoff", "from": "abcdef1234", "text": "## Goal\nship it"},
            {"kind": "handoff", "via": "takeover", "from": "fedcba9876", "text": "taken work"}
        ],
        "total": 3
    }));
    let texts: Vec<&str> = app.lines.iter().map(|l| l.text.as_str()).collect();
    let first = texts.iter().position(|t| t.contains("first")).unwrap();
    let recv = texts
        .iter()
        .position(|t| t.contains("收到会话 abcdef12"))
        .unwrap();
    let took = texts
        .iter()
        .position(|t| t.contains("已接管会话 fedcba98"))
        .unwrap();
    assert!(first < recv && recv < took);
}

#[test]
fn tree_result_opens_a_read_only_viewer_with_indented_ancestry() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/tree", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "tree");
    app.frame(json!({
            "type": "result", "id": sent["id"], "ok": true,
            "data": {"nodes": [
                {"sessionId": "root-1", "name": "", "createdAt": "2026-11-16T09:00:00Z", "forkOf": null},
                {"sessionId": "fork-9", "name": "alt", "createdAt": "2026-11-16T10:00:00Z",
                 "forkOf": {"sessionId": "root-1", "entryIndex": 4}}
            ]}
        }), &mut serve);
    let viewer = app.viewer.as_ref().unwrap();
    assert!(viewer.read_only);
    assert!(viewer.title.contains("分叉"));
    assert!(viewer.text.contains("root-1"));
    assert!(viewer.text.contains("fork-9"));
}

#[test]
fn find_opens_a_picker_and_acts_by_session() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/find MAGIC", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "find");
    assert_eq!(sent["text"], "MAGIC");
    app.frame(json!({
            "type": "result", "id": sent["id"], "ok": true,
            "data": {"hits": [
                {"sessionId": "current-id", "entryIndex": 3, "ts": "2026-11-16T10:00:00Z", "firstLine": "MAGIC here", "snippet": "…MAGIC here…", "orphaned": false},
                {"sessionId": "other-id", "entryIndex": 7, "ts": "2026-11-16T11:00:00Z", "firstLine": "MAGIC there", "snippet": "…MAGIC there…", "orphaned": true}
            ]}
        }), &mut serve);
    assert!(app.picker.as_ref().unwrap().kind == PickerKind::Find);
    // pick the OTHER session → respawn-resume it, no rewind sent
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        &mut serve,
    );
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    assert_eq!(app.respawn, Some(Some("other-id".into())));
    // pick the CURRENT session → rewind to that entry
    app.respawn = None;
    app.picker = None;
    app.session = "current-id".into();
    app.run_slash("/find MAGIC", &mut serve);
    let sent2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    app.frame(json!({
            "type": "result", "id": sent2["id"], "ok": true,
            "data": {"hits": [
                {"sessionId": "current-id", "entryIndex": 3, "ts": "t", "firstLine": "MAGIC", "snippet": "s", "orphaned": false}
            ]}
        }), &mut serve);
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    let rew: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    assert_eq!(rew["cmd"], "rewind");
    assert_eq!(rew["entryIndex"], 3);
    assert_eq!(rew["include"], true, "I4: find recovery is inclusive");
}

#[test]
fn transcript_export_copy_rename_recap_wire_up() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // transcript → read-only viewer with orphan markers
    app.run_slash("/transcript", &mut serve);
    let t1: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(t1["cmd"], "transcript");
    app.frame(json!({"type": "result", "id": t1["id"], "ok": true, "data": {"text": "⟲ user: lost future"}}), &mut serve);
    assert!(app.viewer.as_ref().unwrap().read_only);
    assert!(app.viewer.as_ref().unwrap().text.contains("lost future"));
    // export → chat line with the path
    app.run_slash("/export md", &mut serve);
    let t2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(t2["cmd"], "export");
    app.frame(json!({"type": "result", "id": t2["id"], "ok": true, "data": {"path": "/tmp/x.md", "format": "md"}}), &mut serve);
    assert!(app.lines.iter().any(|l| l.text.contains("/tmp/x.md")));
    // rename → command sent
    app.run_slash("/rename my-session", &mut serve);
    let t3: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    assert_eq!(t3["cmd"], "rename");
    assert_eq!(t3["name"], "my-session");
    // recap → uses the btw streaming dialog
    app.run_slash("/recap", &mut serve);
    let t4: Value = serde_json::from_str(&serve.sent[3]).unwrap();
    assert_eq!(t4["cmd"], "recap");
    // copy with no assistant replies yet: no panic, nothing sent
    app.run_slash("/copy", &mut serve);
    assert_eq!(serve.sent.len(), 4);
}

#[test]
fn context_command_opens_a_breakdown_viewer() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/context", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "context");
    app.frame(json!({
            "type": "result", "id": sent["id"], "ok": true,
            "data": {"system": 900, "skills": 120, "tools": 1500, "history": 3000, "total": 5520, "window": 20000, "pct": 27}
        }), &mut serve);
    let viewer = app.viewer.as_ref().unwrap();
    assert!(viewer.read_only);
    assert!(viewer.text.contains("system"));
    assert!(viewer.text.contains("history"));
    assert!(viewer.text.contains("27%"));
    assert!(viewer.text.contains("5520"));
}

#[test]
fn the_queue_manager_is_inside_the_box_and_every_action_is_clickable() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.local_queue = vec![
        QueuedPrompt::text_only("第一问"),
        QueuedPrompt::text_only("第二问"),
        QueuedPrompt::text_only("第三问"),
    ];

    // /queue focuses the keyboard actions but the always-expanded block remains above the
    // input; no duplicate manager frame is drawn inside the box.
    app.run_slash("/queue", &mut serve);
    assert!(app.queue_manage);
    {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }
    assert!(
        app.queue_buttons.len() >= 11,
        "3 buttons per item + the two bulk actions"
    );
    assert_eq!(
        app.manage_area.height, 0,
        "no duplicate manager inside the box"
    );
    assert!(
        app.queue_area.height >= 5,
        "the expanded block is still above"
    );
    assert!(app.modal_rect.is_none(), "no scrim, nothing centered");
    // one manager owns the keyboard: /todo and /queue never both active
    app.run_slash("/todo 记一条", &mut serve);
    app.run_slash("/todo", &mut serve);
    assert!(
        app.todo_manage && !app.queue_manage,
        "opening /todo set the queue aside"
    );
    app.run_slash("/queue", &mut serve);
    assert!(
        app.queue_manage && !app.todo_manage,
        "and the other way round"
    );
    {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }

    // click [删] on item 1 (find its Remove(0) rect)
    let (del0, _): (Rect, QueueAction) = app
        .queue_buttons
        .iter()
        .find(|(_, act)| *act == QueueAction::Remove(0))
        .cloned()
        .unwrap();
    let cx = del0.x + 2;
    let cy = del0.y;
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(MouseButton::Left),
            column: cx,
            row: cy,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    assert_eq!(
        app.local_queue,
        vec![
            QueuedPrompt::text_only("第二问"),
            QueuedPrompt::text_only("第三问")
        ]
    );
    {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }
    assert!(app.lines.iter().any(|l| l.text.contains("已移除排队 #1")));

    // click [并入] on (new) item 1 → supplement sent, item leaves the queue
    let (sup0, _): (Rect, QueueAction) = app
        .queue_buttons
        .iter()
        .find(|(_, act)| *act == QueueAction::Supplement(0))
        .cloned()
        .unwrap();
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(MouseButton::Left),
            column: sup0.x + 2,
            row: sup0.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    assert_eq!(app.local_queue, vec![QueuedPrompt::text_only("第三问")]);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(
        sent["cmd"], "steer",
        "the merge stops the turn and reruns it with the words"
    );
    assert_eq!(sent["text"], "第二问");
    {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }

    // click [全部并入] → the rest rides the running turn, queue empties
    let (all, _): (Rect, QueueAction) = app
        .queue_buttons
        .iter()
        .find(|(_, act)| *act == QueueAction::SupplementAll)
        .cloned()
        .unwrap();
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(MouseButton::Left),
            column: all.x + 2,
            row: all.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    assert!(app.local_queue.is_empty());
    assert!(!app.queue_manage, "an empty queue closes the manager");
    let sent2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(
        (sent2["cmd"].as_str(), sent2["text"].as_str()),
        (Some("steer"), Some("第三问"))
    );
    // queue more and reopen
    app.local_queue = vec![QueuedPrompt::text_only("x")];
    app.run_slash("/queue", &mut serve);
    {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }

    // click [清空]
    let (clr, _): (Rect, QueueAction) = app
        .queue_buttons
        .iter()
        .find(|(_, act)| *act == QueueAction::ClearAll)
        .cloned()
        .unwrap();
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(MouseButton::Left),
            column: clr.x + 2,
            row: clr.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    assert!(app.local_queue.is_empty());
    assert!(!app.queue_manage, "clearing closes it too");

    // Esc closes while items remain; the standing queue block still lists them
    app.local_queue = vec![QueuedPrompt::text_only("y")];
    app.run_slash("/queue", &mut serve);
    assert!(app.queue_manage);
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut serve,
    );
    assert!(!app.queue_manage);
    {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }
    assert!(
        app.queue_area.height >= 3,
        "items stay visible above the input"
    );
}
#[test]
fn a_new_arrival_while_busy_opens_the_expanded_queue_manager() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // an idle queueing must NOT open the manager — there is nothing running to watch
    app.enqueue_prompt("一".into(), vec![], None);
    assert!(
        !app.queue_manage,
        "an idle session keeps the collapsed state"
    );
    // while a turn runs, a queued prompt is always visible in the expanded block above
    // the input; the keyboard manager inside the box opens on arrival as before
    app.busy = true;
    app.queue_manage = false;
    app.enqueue_prompt("二".into(), vec![], None);
    assert!(app.queue_manage, "a new arrival opens the manager");
    assert_eq!(
        app.queue_sel,
        app.local_queue.len() - 1,
        "the selection follows the newest"
    );
    // clicking the header focuses the keyboard actions
    app.queue_manage = false;
    app.queue_action(&mut serve, QueueAction::Header);
    assert!(app.queue_manage);
    // a permission request keeps the box's rule; the standing queue block stays visible
    app.queue_manage = false;
    app.permission = Some(Permission {
        request: 1,
        name: "bash".into(),
        detail: "ls".into(),
        reason: "check".into(),
        brief: String::new(),
        rules: Vec::new(),
    });
    app.enqueue_prompt("四".into(), vec![], None);
    assert!(!app.queue_manage, "the permission request owns the box");
    // typing never collapses the standing queue block; the draft still reaches the box
    app.permission = None;
    app.queue_manage = true;
    app.input = vec!['a'];
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE),
        &mut serve,
    );
    assert!(
        !app.local_queue.is_empty(),
        "the queue remains listed while typing"
    );
    assert_eq!(
        String::from_iter(app.input.iter()),
        "ba",
        "the key typed into the box (inserts at the cursor, which sits before the draft char)"
    );
}

#[test]
fn the_queue_is_an_always_expanded_block_above_the_input() {
    use ratatui::{
        Terminal,
        backend::{Backend, TestBackend},
    };
    let mut app = App::new();
    let mut serve = Serve::mock();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    // nothing queued: no block, the input where it always is
    terminal.draw(|f| app.draw(f)).unwrap();
    assert_eq!(app.queue_area.height, 0, "no block for an empty queue");
    let (input_y, chat_h) = (app.input_area.y, app.chat_area.height);
    app.local_queue = vec![
        QueuedPrompt::text_only("请部署"),
        QueuedPrompt::text_only("部署完后测试"),
    ];
    terminal.draw(|f| app.draw(f)).unwrap();
    assert_eq!(
        app.queue_area.height, 5,
        "header + two items + bulk row + separator"
    );
    assert_eq!(
        app.queue_area.bottom(),
        app.input_area.y,
        "right above the input"
    );
    assert_eq!(app.input_area.y, input_y, "the input stays where it is");
    assert_eq!(
        app.chat_area.height,
        chat_h - 5,
        "the chat gives up the expanded block's rows"
    );
    let buffer = terminal.backend().buffer();
    let row = |y: u16| -> String {
        (0..80)
            .map(|x| buffer[(x, y)].symbol())
            .collect::<String>()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    };
    assert!(
        row(app.queue_area.y).contains("已排队2"),
        "header counts them"
    );
    assert!(
        row(app.queue_area.y + 1).contains("请部署"),
        "item one shown"
    );
    assert!(
        row(app.queue_area.y + 2).contains("部署完后测试"),
        "item two shown"
    );
    assert!(
        row(app.queue_area.y + 4).contains("────"),
        "separator line before input"
    );
    assert!(
        app.queue_buttons
            .iter()
            .any(|(_, a)| *a == QueueAction::Edit(0)),
        "each item row carries its buttons"
    );
    // a manager never replaces or collapses the expanded block (no duplicate rows)
    app.run_slash("/queue", &mut serve);
    terminal.draw(|f| app.draw(f)).unwrap();
    assert_eq!(app.queue_area.height, 5, "the block stays expanded");
    assert_eq!(app.manage_area.height, 0, "no duplicate inside the box");
    // clicking the header focuses the keyboard actions, the rows stay
    let q = app.queue_area;
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        q.x + 4,
        q.y,
    );
    assert!(app.queue_manage);
    // more queued items make the block taller, not collapsed
    for i in 3..=9 {
        app.local_queue
            .push(QueuedPrompt::text_only(&format!("第 {i} 条")));
    }
    terminal.draw(|f| app.draw(f)).unwrap();
    assert!(app.queue_area.height > 5, "a longer queue grows the block");
    assert!(
        app.queue_area.height <= 24 / 3,
        "bounded by a third of the terminal"
    );
    // the queue emptying removes the block and gives the rows back
    app.local_queue.clear();
    terminal.draw(|f| app.draw(f)).unwrap();
    assert_eq!(app.queue_area.height, 0);
}

#[test]
fn the_queue_manager_gives_the_rule_to_a_permission_request() {
    // the queue is the surface most likely to be open while a turn runs, and that is
    // exactly when a permission request arrives: the request owns the rule, and the
    // manager collapses back to its line rather than drawing a second frame
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.local_queue = vec![
        QueuedPrompt::text_only("第一问"),
        QueuedPrompt::text_only("第二问"),
    ];
    app.run_slash("/queue", &mut serve);
    assert!(app.queue_manage);
    app.permission = Some(Permission {
        request: 1,
        name: "bash".into(),
        detail: "git push origin main".into(),
        reason: "publishes to a remote".into(),
        brief: String::new(),
        rules: Vec::new(),
    });
    let mut term = Terminal::new(TestBackend::new(100, 26)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    assert!(!app.queue_manage, "the queue yielded keyboard focus");
    assert!(
        app.queue_area.height >= 4,
        "the expanded queue block stays visible above the input"
    );
    let rule: String = (0..100u16)
        .map(|x| {
            term.backend().buffer()[(x, app.perm_area.y)]
                .symbol()
                .to_string()
        })
        .collect::<String>()
        .replace(' ', "");
    assert!(
        rule.contains("bash"),
        "the request speaks from the rule: {rule}"
    );
    assert!(
        !rule.contains("已排队"),
        "the queue's own title is gone: {rule}"
    );
}

#[test]
fn steer_keeps_the_turn_and_continues_with_the_queued_words_or_sends_them_when_idle() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.local_queue = vec![
        QueuedPrompt::text_only("请部署"),
        QueuedPrompt::text_only("部署完后测试"),
    ];
    app.queue_manage = true; // the manager is where a prompt is acted on
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let steer = |app: &App, i: usize| {
        app.queue_buttons
            .iter()
            .find(|(_, a)| *a == QueueAction::Supplement(i))
            .map(|(r, _)| *r)
            .unwrap()
    };
    // the running prompt, with what its stopped attempt printed so far
    app.push_user("写发布说明");
    app.lines.last_mut().unwrap().prompt_state = Some(PromptState::Running);
    app.push("旧的半截回答", Tone::Text);
    // click [并入] on the second prompt: it leaves the queue and goes to serve as a steer
    let rect = steer(&app, 1);
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        rect.x + 2,
        rect.y,
    );
    assert_eq!(app.local_queue, vec![QueuedPrompt::text_only("请部署")]);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["text"].as_str()),
        (Some("steer"), Some("部署完后测试"))
    );
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"steered": true}}),
        &mut serve,
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("接着处理：部署完后测试"))
    );
    // the new sentence is its own line; the original bubble and what it already printed stay
    app.frame(
        json!({"type": "steered", "text": "部署完后测试"}),
        &mut serve,
    );
    let users: Vec<_> = app.lines.iter().filter(|l| l.tone == Tone::User).collect();
    assert_eq!(
        users.len(),
        2,
        "{:?}",
        users.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    assert!(users[0].text.contains("写发布说明"), "{:?}", users[0].text);
    assert!(
        users[1].text.contains("部署完后测试") && !users[1].text.contains("写发布说明"),
        "{:?}",
        users[1].text
    );
    assert_eq!(users[1].prompt_state, Some(PromptState::Running));
    assert!(
        app.lines.iter().any(|l| l.text.contains("旧的半截回答")),
        "the work so far stays"
    );
    assert!(app.busy, "the same turn goes on");
    // a steer that found no turn (it ended just then) goes out as a prompt of its own
    app.local_queue.push(QueuedPrompt::text_only("晚到的"));
    terminal.draw(|f| app.draw(f)).unwrap();
    let rect = steer(&app, 1);
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        rect.x + 2,
        rect.y,
    );
    let late: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(late["cmd"], "steer");
    app.busy = false;
    app.frame(
        json!({"type": "result", "id": late["id"], "ok": true, "data": {"steered": false}}),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["text"].as_str()),
        (Some("prompt"), Some("晚到的"))
    );
    app.frame(
        json!({"type": "result", "id": app.prompt_id, "ok": true, "data": {}}),
        &mut serve,
    );
    app.local_queue = vec![QueuedPrompt::text_only("请部署")];
    // idle: [并入] sends the prompt now — steering wakes the session either way
    app.busy = false;
    app.queue_manage = true;
    terminal.draw(|f| app.draw(f)).unwrap();
    let rect = steer(&app, 0);
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        rect.x + 2,
        rect.y,
    );
    assert!(app.local_queue.is_empty());
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["text"].as_str()),
        (Some("prompt"), Some("请部署"))
    );
    assert!(app.busy, "that prompt started a turn");
    // a click on a row's text picks it, it does not steer
    app.local_queue.push(QueuedPrompt::text_only("第三条"));
    app.busy = false;
    app.queue_manage = true;
    app.queue_sel = 1;
    terminal.draw(|f| app.draw(f)).unwrap();
    let top = app.queue_area;
    // the first prompt row sits under the expanded block's header
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        top.x + 4,
        top.y + 1,
    );
    assert_eq!(app.local_queue.len(), 1, "the row's text is not a button");
    assert_eq!(app.queue_sel, 0, "and the click only moved the ❯");
}

/// `/discuss <model> <topic>`: the words go to serve first (it owns the catalog), the
/// topic is submitted only once the discussion is open, and the selector never reaches
/// the model. A model serve cannot resolve leaves the draft where it was.
#[test]
fn a_discussion_borrows_a_model_and_gives_it_back() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.model = "p/gpt".into();
    app.run_slash("/discuss smart 讨论权限模型", &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (
            sent["cmd"].as_str(),
            sent["on"].as_str(),
            sent["text"].as_str()
        ),
        (Some("discuss"), Some("on"), Some("smart 讨论权限模型")),
        "{sent}"
    );
    assert_eq!(
        serve.sent.len(),
        1,
        "the topic waits for the model to resolve"
    );
    let id = sent["id"].clone();
    app.frame(
        json!({"type": "result", "id": id, "ok": true, "data": {
            "on": true, "mode": "readonly", "model": "p/opus", "modelBefore": "p/gpt",
            "effort": "low", "efforts": ["low", "high"], "effortBefore": "high",
            "topic": "讨论权限模型"
        }}),
        &mut serve,
    );
    assert!(app.discuss_on);
    assert_eq!(app.mode, "readonly", "the chip follows serve");
    assert_eq!(
        app.model, "p/opus",
        "the label says what these turns run on"
    );
    assert_eq!(app.effort, "low", "the effort follows the borrowed model");
    assert_eq!(app.efforts, vec!["low", "high"]);
    assert_eq!(app.effort, "low", "the effort follows the borrowed model");
    assert_eq!(app.efforts, vec!["low", "high"]);
    let said = texts(&app).join("\n");
    assert!(
        said.contains("p/opus") && said.contains("p/gpt"),
        "the borrow and the return are both stated: {said}"
    );
    let now: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (now["cmd"].as_str(), now["text"].as_str()),
        (Some("prompt"), Some("讨论权限模型")),
        "the selector is taken out; the model sees only the topic"
    );

    // a selector serve refuses: nothing opens, nothing sends, the words come back to edit
    let mut app2 = App::new();
    let mut serve2 = Serve::mock();
    app2.run_slash("/discuss nope 讨论一下", &mut serve2);
    assert_eq!(serve2.sent.len(), 1);
    let id2 = serde_json::from_str::<Value>(serve2.sent.last().unwrap()).unwrap()["id"].clone();
    app2.frame(
        json!({"type": "result", "id": id2, "ok": false, "error": "unknown model group \"nope\""}),
        &mut serve2,
    );
    assert_eq!(
        app2.input.iter().collect::<String>(),
        "/discuss nope 讨论一下",
        "the draft comes back whole, to be corrected"
    );
    assert_eq!(serve2.sent.len(), 1, "and no prompt went out in its place");
    assert!(!app2.discuss_on);

    let mut app3 = App::new();
    let mut serve3 = Serve::mock();
    app3.run_slash("/discuss fast topic", &mut serve3);
    let id3 = serde_json::from_str::<Value>(serve3.sent.last().unwrap()).unwrap()["id"].clone();
    app3.frame(
        json!({"type": "result", "id": id3, "ok": false,
            "error": "fast is not configured", "data": {"help": "configure fast"}}),
        &mut serve3,
    );
    assert_eq!(app3.input.iter().collect::<String>(), "/discuss fast topic");
    assert_eq!(
        app3.input_note.as_ref().map(|note| note.text.as_str()),
        Some("configure fast")
    );
    assert_eq!(serve3.sent.len(), 1);
}

/// The two kinds of prompt, enforced: nothing you are asked to answer covers the screen
/// any more — every one of them works inside the input box (or, for the prompt menu,
/// floats beside the bubble it names). The transcript reader is the deliberate
/// exception: it is a document, not a prompt, and it dims what is behind it.
#[test]
fn only_the_reader_still_dims_the_screen() {
    use ratatui::{Terminal, backend::TestBackend};
    let cases: Vec<(&str, fn(&mut App, &mut Serve))> = vec![
        ("the permission request", |a, _| {
            a.permission = Some(Permission {
                request: 1,
                name: "bash".into(),
                detail: "git push origin main".into(),
                reason: "publishes to a remote".into(),
                brief: String::new(),
                rules: Vec::new(),
            });
        }),
        ("the full-access card", |a, _| a.full_access = Some(false)),
        ("a picker", |a, _| a.open_mode_picker()),
        ("the /todo manager", |a, s| {
            a.run_slash("/todo 记一条", s);
            a.run_slash("/todo", s);
            assert!(a.todo_manage);
        }),
        ("the /queue manager", |a, s| {
            a.local_queue = vec![QueuedPrompt::text_only("排队一")];
            a.run_slash("/queue", s);
            assert!(a.queue_manage);
        }),
        ("the /problems manager", |a, s| {
            a.frame(diag_frame("src/a.ts", 12, "error", "bad type"), s);
            a.run_slash("/problems", s);
            assert!(a.problems_manage);
        }),
        ("a ?choice panel", |a, _| {
            a.stream = "?choice\n1. 甲\n2. 乙".into();
            a.commit_stream();
            assert!(a.choices.is_some());
        }),
        ("the prompt menu", |a, _| {
            a.push_user("第一问");
            a.prompt_menu = Some(0);
            a.prompt_menu_at = (40, 6);
        }),
        ("the completion popup", |a, _| {
            a.input = "/mo".chars().collect();
            a.cursor = a.input.len();
            a.refresh_popup();
            assert!(a.popup.is_some());
        }),
    ];
    for (name, open) in cases {
        let mut app = App::new();
        let mut serve = Serve::mock();
        open(&mut app, &mut serve);
        let mut term = Terminal::new(TestBackend::new(110, 30)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        assert!(
            app.modal_rect.is_none(),
            "{name} must not put a scrim over the conversation"
        );
    }
    // and the reader does: the one surface that is allowed to
    let mut app = App::new();
    app.push_user("第一问");
    app.push("回答", Tone::Text);
    app.open_transcript();
    let mut term = Terminal::new(TestBackend::new(110, 30)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    assert!(app.modal_rect.is_some(), "the reader is modal by design");
}

#[test]
fn only_one_manager_owns_the_input_box_at_a_time() {
    // /todo, /queue and /problems each want the box's rule: opening one sets the others
    // aside, so the title and the keys never describe two lists at once
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.local_queue = vec![QueuedPrompt::text_only("排队一")];
    app.run_slash("/todo 记一条", &mut serve);
    app.frame(diag_frame("src/a.ts", 12, "error", "bad type"), &mut serve);
    app.run_slash("/todo", &mut serve);
    assert!(app.todo_manage);
    app.run_slash("/queue", &mut serve);
    assert!(
        app.queue_manage && !app.todo_manage,
        "the queue took the rule"
    );
    app.run_slash("/problems", &mut serve);
    assert!(
        app.problems_manage && !app.queue_manage,
        "diagnostics took it back"
    );
    app.run_slash("/todo", &mut serve);
    assert!(
        app.todo_manage && !app.problems_manage,
        "and the to-dos again"
    );
}

#[test]
fn the_queue_manager_is_fully_keyboard_driven() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.local_queue = ["一", "二", "三", "四"]
        .map(QueuedPrompt::text_only)
        .to_vec();
    app.run_slash("/queue", &mut serve);
    let key = |app: &mut App, serve: &mut Serve, code| {
        app.key(
            crossterm::event::KeyEvent::new(code, KeyModifiers::NONE),
            serve,
        )
    };
    key(&mut app, &mut serve, KeyCode::Down);
    key(&mut app, &mut serve, KeyCode::Char('d'));
    assert_eq!(
        app.local_queue,
        ["一", "三", "四"].map(QueuedPrompt::text_only).to_vec()
    );
    assert!(
        app.input.is_empty(),
        "the manager's keys never type into the input"
    );
    key(&mut app, &mut serve, KeyCode::Char('3'));
    key(&mut app, &mut serve, KeyCode::Enter);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["text"].as_str()),
        (Some("steer"), Some("四"))
    );
    assert_eq!(
        app.queue_sel, 1,
        "selection clamps after the last row leaves"
    );
    key(&mut app, &mut serve, KeyCode::Up);
    key(&mut app, &mut serve, KeyCode::Up);
    assert_eq!(app.queue_sel, 0);
    assert!(app.queue_manage, "items left: still open");
    key(&mut app, &mut serve, KeyCode::Char('a'));
    assert!(app.local_queue.is_empty());
    assert!(
        !app.queue_manage,
        "merge all empties the queue and closes the manager"
    );
    // merging the last item one by one closes it as well
    app.local_queue = ["五", "六"].map(QueuedPrompt::text_only).to_vec();
    app.run_slash("/queue", &mut serve);
    key(&mut app, &mut serve, KeyCode::Enter);
    assert!(app.queue_manage);
    key(&mut app, &mut serve, KeyCode::Enter);
    assert!(app.local_queue.is_empty());
    assert!(!app.queue_manage);
    // q closes while items remain
    app.local_queue = vec![QueuedPrompt::text_only("x")];
    app.run_slash("/queue", &mut serve);
    key(&mut app, &mut serve, KeyCode::Char('q'));
    assert!(!app.queue_manage);
    // and `/` reaches the input box: managing never traps the keyboard
    app.run_slash("/queue", &mut serve);
    key(&mut app, &mut serve, KeyCode::Char('/'));
    assert!(!app.queue_manage, "`/` stepped the manager aside");
    assert_eq!(app.input.iter().collect::<String>(), "/");
}

#[test]
fn usage_opens_a_report_viewer_and_insights_reports_path() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/usage", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "usage");
    app.frame(
        json!({
            "type": "result", "id": sent["id"], "ok": true,
            "data": {"totalCostUsd": 0.1234, "byModel": [
                {"model": "mock/mock", "requests": 7, "input": 1000, "output": 400, "costUsd": 0.12}
            ], "bySession": [
                {"id": "abcdef12", "name": "demo", "costUsd": 0.12, "messages": 9}
            ]}
        }),
        &mut serve,
    );
    let viewer = app.viewer.as_ref().unwrap();
    assert!(viewer.read_only);
    assert!(viewer.text.contains("mock/mock"));
    assert!(viewer.text.contains("7"));
    assert!(viewer.text.contains("0.1234"));

    app.run_slash("/insights", &mut serve);
    let sent2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent2["cmd"], "insights");
    app.frame(
        json!({"type": "result", "id": sent2["id"], "ok": true, "data": {"path": "/tmp/ins.html"}}),
        &mut serve,
    );
    assert!(app.lines.iter().any(|l| l.text.contains("/tmp/ins.html")));
}

#[test]
fn timestamps_toggle_prefixes_lines_and_density_controls_tool_detail() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push_tool(
        "⚙ bash echo hi",
        Tone::Muted,
        Some("line one\nline two\n".into()),
    );
    app.push_tool("⚙ bash bad", Tone::Warning, Some("boom\ntrace".into()));

    // density 1 (default): a failed call stays one line too, its output in the viewer
    let lines = app.chat_lines();
    assert!(
        lines.iter().all(|l| !l.text.contains("boom")),
        "no inline error block at density 1"
    );

    // density 0: compact — no output preview even for errors
    app.run_slash("/density 0", &mut serve);
    let lines = app.chat_lines();
    assert!(
        lines.iter().all(|l| !l.text.contains("boom")),
        "density 0 hides previews"
    );
    assert!(
        lines.iter().any(|l| l.text.starts_with("⚙")),
        "tool names stay"
    );

    // density 2: full — successful tools also show output
    app.run_slash("/density 2", &mut serve);
    let lines = app.chat_lines();
    assert!(
        lines.iter().any(|l| l.text.contains("line one")),
        "density 2 shows success output"
    );

    // back to default; timestamps off by default
    app.run_slash("/density", &mut serve);
    app.run_slash("/timestamps", &mut serve);
    let lines = app.chat_lines();
    assert!(
        lines.iter().any(|l| {
            let t = l.text.strip_prefix('[');
            t.is_some_and(|rest| rest.starts_with(char::is_numeric))
        }),
        "timestamps prefix [HH:MM"
    );
    assert!(app.lines.iter().any(|l| l.text.contains("时间戳")));
}

#[test]
fn autocompact_shows_and_sets_threshold() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // bare: reads current value from status-like result
    app.run_slash("/autocompact", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "status");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"autocompact": 0.5}}),
        &mut serve,
    );
    assert!(app.lines.iter().any(|l| l.text.contains("50%")));

    app.run_slash("/autocompact 60%", &mut serve);
    let sent2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent2["cmd"], "set_autocompact");
    assert_eq!(sent2["value"], "60%");
    app.frame(
        json!({"type": "result", "id": sent2["id"], "ok": true, "data": {"autocompact": 0.6}}),
        &mut serve,
    );
    assert!(app.lines.iter().any(|l| l.text.contains("60")));

    app.run_slash("/autocompact off", &mut serve);
    let sent3: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    assert_eq!(sent3["value"], "off");
}

#[test]
fn statusline_template_replaces_known_placeholders_and_off_restores() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.model = "m1".into();
    app.mode = "ask".into();
    app.session = "sess9".into();
    app.context_tokens = 1000;
    app.context_window = 4000;
    app.cost = 0.5;
    let default = app.status_segments_text();
    assert!(default.contains("sess9"), "no template: default status");
    assert!(
        !default.contains("m1"),
        "model moved to the input block: {default}"
    );

    app.statusline = Some("{model}|{mode}|{pct}%|{unknown}".into());
    app.discuss_on = true;
    app.discuss_model_before = Some("m0".into());
    let text = app.status_segments_text();
    assert!(!text.contains("✎discuss"), "custom templates remain opt-in");
    app.statusline = Some("{model}|{mode}|{pct}%|{discuss}|{unknown}".into());
    let text = app.status_segments_text();
    assert!(
        text.contains("✎discuss m1 → m0"),
        "the discuss placeholder names both models: {text}"
    );
    assert!(text.contains("m1|ask"), "placeholders replaced: {text}");
    assert!(text.contains("25%"), "pct computed: {text}");
    assert!(
        text.contains("{unknown}"),
        "unknown placeholders stay verbatim: {text}"
    );

    app.run_slash("/statusline off", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "set_statusline");
    assert_eq!(sent["template"], serde_json::Value::Null);
    app.run_slash("/statusline", &mut serve);
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("{model}") && l.text.contains("{ctx}"))
    );
}

#[test]
fn preset_save_uses_current_input_and_picker_fills_without_sending() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.input = "固定开场白文本".chars().collect();
    app.cursor = app.input.len();
    app.run_slash("/preset save open", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "preset_save");
    assert_eq!(sent["name"], "open");
    assert_eq!(sent["text"], "固定开场白文本");
    // input is cleared after saving as a confirmation
    assert!(app.input.is_empty());

    // bare /preset opens a picker from preset_list
    app.run_slash("/preset", &mut serve);
    let sent2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent2["cmd"], "preset_list");
    app.frame(
        json!({
            "type": "result", "id": sent2["id"], "ok": true,
            "data": {"presets": [{"name": "open", "preview": "固定开场白文本"}]}
        }),
        &mut serve,
    );
    assert!(app.picker.as_ref().unwrap().kind == PickerKind::Preset);
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    let get: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    assert_eq!(get["cmd"], "preset_get");
    app.frame(
        json!({
            "type": "result", "id": get["id"], "ok": true, "data": {"text": "固定开场白文本"}
        }),
        &mut serve,
    );
    // the preset fills the input but nothing is sent
    assert_eq!(app.input.iter().collect::<String>(), "固定开场白文本");
    assert_eq!(serve.sent.len(), 3);

    // /preset <name> fills directly
    app.run_slash("/preset open", &mut serve);
    let sent4: Value = serde_json::from_str(&serve.sent[3]).unwrap();
    assert_eq!(sent4["cmd"], "preset_get");
    assert_eq!(sent4["name"], "open");
}

#[test]
fn timestamps_are_recorded_at_push_time_not_render_time() {
    let mut app = App::new();
    app.push("old line", Tone::Muted); // timestamps OFF: recorded ts still lands on the line
    app.timestamps = true;
    app.push("new line", Tone::Muted);
    let lines = app.chat_lines();
    let old = lines.iter().find(|l| l.text.contains("old line")).unwrap();
    let new = lines.iter().find(|l| l.text.contains("new line")).unwrap();
    // lines pushed before enabling show their TRUE recorded push time (not render time)
    assert!(
        old.text.starts_with('['),
        "recorded ts exists even if pushed while disabled"
    );
    assert!(
        new.text.starts_with('['),
        "line pushed while enabled gets a prefix"
    );
    // the prefix is stable across renders (recorded, not recomputed)
    let again = app.chat_lines();
    let new2 = again.iter().find(|l| l.text.contains("new line")).unwrap();
    assert_eq!(new.text, new2.text);
}
