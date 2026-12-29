use super::*;

#[test]
fn elapsed_and_token_formats() {
    assert_eq!(App::fmt_elapsed(42), "42s");
    assert_eq!(App::fmt_elapsed(59), "59s");
    assert_eq!(App::fmt_elapsed(60), "1m00s");
    assert_eq!(App::fmt_elapsed(802), "13m22s");
    assert_eq!(App::fmt_elapsed(5432), "1h30m");
    assert_eq!(App::fmt_tokens(0), "0");
    assert_eq!(App::fmt_tokens(500), "500");
    assert_eq!(App::fmt_tokens(999), "999");
    assert_eq!(App::fmt_tokens(14_000), "14.0k");
    assert_eq!(App::fmt_tokens(1_500_000), "1.5M");
}

#[test]
fn busy_rule_shows_elapsed_and_received() {
    let mut app = App::new();
    app.busy = true;
    app.turn_started = Some(std::time::Instant::now());
    app.turn_chars = 14_000;
    let s = app.work_text();
    assert!(s.contains("↓14.0k"), "received chars shown while busy: {s}");
    assert!(s.contains('s'), "elapsed shown: {s}");
    assert!(
        !app.status_segments_text().contains("↓14.0k"),
        "not in the status bar anymore"
    );
    // idle stays clean
    app.busy = false;
    app.turn_started = None;
    assert_eq!(app.work_text(), App::idle_text());
}

#[test]
fn stream_deltas_count_into_turn_chars() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        serde_json::json!({"type": "stream", "event": {"type": "text", "delta": "hello 世界"}}),
        &mut serve,
    );
    app.frame(
        serde_json::json!({"type": "stream", "event": {"type": "thinking", "delta": "!!"}}),
        &mut serve,
    );
    assert_eq!(app.turn_chars, 10, "text and thinking deltas both count");
}

#[test]
fn tip_line_rotates_every_20s() {
    assert!(TIPS.len() >= 4, "a real pool, not a one-liner");
    assert_eq!(App::tip_for(0), App::tip_for(19), "stable within a window");
    assert_eq!(App::tip_for(20), App::tip_for(39));
    assert_ne!(App::tip_for(0), App::tip_for(20), "rotates across windows");
    assert!(
        TIPS.iter()
            .any(|(zh, en)| crate::lang::t(zh, en) == App::tip_for(37)),
        "always a pool member"
    );
}

#[test]
fn restart_quits_carrying_session_and_mode() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/restart", &mut serve);
    assert!(
        !app.quit && app.restart.is_none(),
        "no session yet → refuse"
    );
    app.session_full = "a1b2c3d4e5f67890".into();
    app.mode = "auto".into();
    app.busy = true;
    app.run_slash("/restart", &mut serve);
    assert!(!app.quit && app.restart.is_none(), "busy turn → refuse");
    app.busy = false;
    app.run_slash("/restart", &mut serve);
    assert!(app.quit);
    // nothing was said in this session yet: its file goes away as serve closes, so the
    // fresh TUI opens a new one instead of resuming a session that is gone
    assert_eq!(
        app.restart,
        Some(RestartRequest {
            resume: None,
            mode: "auto".into(),
            plan: false,
        })
    );
    app.quit = false;
    app.restart = None;
    // once something is in it — serve said so with hello, or a prompt went out — it is resumed
    app.session_holds_content = true;
    app.plan_mode = true;
    app.run_slash("/restart", &mut serve);
    assert_eq!(
        app.restart,
        Some(RestartRequest {
            resume: Some("a1b2c3d4e5f67890".into()),
            mode: "auto".into(),
            plan: true,
        })
    );
    app.quit = false;
    app.restart = None;
    app.session_holds_content = false;
    app.prompt_sent = true;
    app.run_slash("/restart", &mut serve);
    assert_eq!(
        app.restart.as_ref().and_then(|r| r.resume.as_deref()),
        Some("a1b2c3d4e5f67890"),
        "a prompt sent in this run counts"
    );
}

#[test]
fn restart_hello_and_each_prompt_decide_whether_the_session_is_resumed() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.session_full = "a1b2c3d4e5f67890".into();
    app.frame(json!({"type": "hello", "sessionId": "a1b2c3d4e5f67890", "holdsContent": false, "model": "m/a", "mode": "ask"}), &mut serve);
    app.run_slash("/restart", &mut serve);
    assert_eq!(
        app.restart.as_ref().map(|r| r.resume.clone()),
        Some(None),
        "hello: nothing in it → a new session"
    );
    // a prompt goes out: from now on the session is worth resuming
    app.quit = false;
    app.restart = None;
    app.input = "hello".chars().collect();
    app.cursor = app.input.len();
    app.send_prompt(&mut serve);
    assert!(
        serve.sent.iter().any(|s| s.contains("prompt")),
        "the prompt went out"
    );
    app.busy = false; // the turn ended
    app.run_slash("/restart", &mut serve);
    assert_eq!(
        app.restart.as_ref().map(|r| r.resume.clone()),
        Some(Some("a1b2c3d4e5f67890".into()))
    );
    // /trust yes with a reload takes the same road
    app.quit = false;
    app.restart = None;
    app.run_slash("/trust yes", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    app.frame(json!({"type": "result", "id": sent["id"], "ok": true, "data": {"trusted": true, "gated": [], "reload": true}}), &mut serve);
    assert!(
        app.quit && app.restart.is_some(),
        "serve is respawned for the hooks to load"
    );
    // a serve that predates holdsContent: assume there is something (never drop a transcript)
    let mut old = App::new();
    old.session_full = "a1b2c3d4e5f67890".into();
    old.frame(
        json!({"type": "hello", "sessionId": "a1b2c3d4e5f67890", "model": "m/a", "mode": "ask"}),
        &mut serve,
    );
    old.run_slash("/restart", &mut serve);
    assert_eq!(
        old.restart.as_ref().and_then(|r| r.resume.as_deref()),
        Some("a1b2c3d4e5f67890")
    );
}

#[test]
fn exit_note_carries_session_and_resume_command() {
    let mut app = App::new();
    assert!(app.exit_note().is_none(), "no handshake → no note");
    app.session_full = "a1b2c3d4e5f67890".into();
    let note = app.exit_note().expect("note once serve handshook");
    assert!(note.contains("a1b2c3d4e5f67890"), "full session id: {note}");
    assert!(note.contains("tango --resume a1b2c3d4e5f67890"), "{note}");
}

#[test]
fn exit_discard_and_purge_arm_the_fate_and_quit() {
    for cmd in [
        "/exit --discard",
        "/quit --discard",
        ":q --discard",
        "/exit --trash",
    ] {
        let mut app = App::new();
        let mut serve = Serve::mock();
        app.session_full = "a1b2c3d4e5f67890".into();
        app.run_slash(cmd, &mut serve);
        assert!(app.quit, "{cmd} quits");
        assert_eq!(app.discard_on_exit, Some("trash"), "{cmd}");
        let note = app
            .exit_note()
            .expect("a note: the session went to the recycle bin");
        assert!(
            note.contains("tango sessions restore --last"),
            "{cmd}: {note}"
        );
    }
    for cmd in [
        "/exit --purge",
        "/quit --purge",
        ":q --purge",
        "/exit-purge",
        "/purge",
    ] {
        let mut app = App::new();
        let mut serve = Serve::mock();
        app.session_full = "a1b2c3d4e5f67890".into();
        app.run_slash(cmd, &mut serve);
        assert!(app.quit, "{cmd} quits");
        assert_eq!(app.discard_on_exit, Some("purge"), "{cmd}");
        assert!(app.exit_note().is_none(), "{cmd}: nothing to resume");
    }
    // bare /exit keeps the session, exactly as before
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/exit", &mut serve);
    assert!(app.quit && app.discard_on_exit.is_none());
}

#[test]
fn purge_checks_the_local_state_and_warns_unless_forced() {
    let dir = std::env::temp_dir().join(format!("tango-purge-check-{}", std::process::id()));
    let bare = std::env::temp_dir().join(format!("tango-purge-bare-{}.git", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&bare);
    std::fs::create_dir_all(&dir).unwrap();
    let ok = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        let _ = std::fs::remove_dir_all(&dir);
        return; // no git on this machine
    }
    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(args)
            .stdin(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(git(&["symbolic-ref", "HEAD", "refs/heads/main"]));
    assert!(git(&["config", "user.email", "t@example.com"]));
    assert!(git(&["config", "user.name", "t"]));
    std::fs::write(dir.join("a.txt"), "one").unwrap();
    assert!(git(&["add", "a.txt"]));
    assert!(git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "-m",
        "init"
    ]));
    let app_in = || {
        let mut app = App::new();
        app.session_full = "a1b2c3d4e5f67890".into();
        app.serve_cwd = Some(dir.clone());
        app
    };
    let shown = |app: &App| {
        app.lines
            .iter()
            .map(|l| l.text.clone())
            .collect::<Vec<_>>()
            .join("\n")
    };

    // clean tree on main: safe → /purge quits and deletes the session
    let mut serve = Serve::mock();
    let mut app = app_in();
    app.run_slash("/purge", &mut serve);
    assert!(app.quit, "a clean repo purges at once");
    assert_eq!(app.discard_on_exit, Some("purge"));
    assert!(app.exit_note().is_none());

    // uncommitted change blocks it: nothing quits, the reason + override are shown
    std::fs::write(dir.join("a.txt"), "two").unwrap();
    let mut app = app_in();
    app.run_slash("/purge", &mut serve);
    assert!(
        !app.quit && app.discard_on_exit.is_none(),
        "a dirty tree blocked the purge"
    );
    let text = shown(&app);
    assert!(text.contains("未提交") && text.contains("a.txt"), "{text}");
    assert!(text.contains("/purge --force"), "{text}");
    for cmd in [
        "/exit-purge",
        "/exit --purge",
        "/quit --purge",
        ":q --purge",
    ] {
        app.run_slash(cmd, &mut serve);
        assert!(!app.quit, "{cmd} is gated the same way while dirty");
    }
    // --force overrides, on every spelling
    for cmd in [
        "/purge --force",
        "/exit-purge --force",
        "/exit --purge --force",
    ] {
        let mut a = app_in();
        a.run_slash(cmd, &mut serve);
        assert!(
            a.quit && a.discard_on_exit == Some("purge"),
            "{cmd} forced the purge"
        );
    }

    // commit: now a branch ahead of origin/main is blocked as unmerged, and as unpushed
    assert!(git(&["add", "a.txt"]));
    assert!(git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "-m",
        "second"
    ]));
    assert!(
        Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(&bare)
            .status()
            .is_ok_and(|s| s.success())
    );
    let bare_s = bare.to_str().unwrap();
    assert!(git(&["remote", "add", "origin", bare_s]));
    assert!(git(&["push", "-q", "-u", "origin", "main"]));
    assert!(git(&["checkout", "-q", "-b", "feat/unmerged"]));
    std::fs::write(dir.join("b.txt"), "feature").unwrap();
    assert!(git(&["add", "b.txt"]));
    assert!(git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "-m",
        "feature"
    ]));
    assert!(git(&["push", "-q", "-u", "origin", "feat/unmerged"]));
    std::fs::write(dir.join("c.txt"), "more").unwrap();
    assert!(git(&["add", "c.txt"]));
    assert!(git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "-m",
        "more"
    ]));
    let mut app = app_in();
    app.run_slash("/exit-purge", &mut serve);
    assert!(!app.quit, "an unmerged branch blocked the purge");
    let text = shown(&app);
    assert!(
        text.contains("还没合并到 main") && text.contains("feat/unmerged"),
        "the unmerged branch is named: {text}"
    );
    assert!(text.contains("还没推送到 origin/feat/unmerged"), "{text}");

    // back on main with an unpushed commit: named as not pushed
    assert!(git(&["checkout", "-q", "main"]));
    std::fs::write(dir.join("a.txt"), "three").unwrap();
    assert!(git(&["add", "a.txt"]));
    assert!(git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "-m",
        "third"
    ]));
    let mut app = app_in();
    app.run_slash("/purge", &mut serve);
    assert!(!app.quit, "an unpushed commit blocked the purge");
    let text = shown(&app);
    assert!(
        text.contains("还没推送到 origin/main"),
        "the unpushed commit is named: {text}"
    );

    // a running turn or queued prompts block too, even in a clean tree
    assert!(git(&["push", "-q", "origin", "main"]));
    let mut app = app_in();
    app.busy = true;
    app.run_slash("/purge", &mut serve);
    assert!(!app.quit, "a running turn blocked the purge");
    assert!(shown(&app).contains("回合"));
    app.busy = false;
    app.local_queue.push(QueuedPrompt {
        text: "later".into(),
        images: vec![],
        label: None,
        choice: None,
        todo: None,
    });
    app.run_slash("/purge", &mut serve);
    assert!(!app.quit, "a queued prompt blocked the purge");
    assert!(shown(&app).contains("队列"));
    // ...and with those cleared the very same clean repo purges again
    app.local_queue.clear();
    app.run_slash("/purge", &mut serve);
    assert!(app.quit && app.discard_on_exit == Some("purge"));

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&bare);
}

#[test]
fn exit_rejects_an_unknown_flag_instead_of_quitting() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/exit --bogus", &mut serve);
    assert!(!app.quit, "an unknown flag must not quit silently");
    assert!(app.discard_on_exit.is_none());
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("/exit [--discard|--purge]")),
        "{:?}",
        app.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    assert!(serve.sent.is_empty(), "nothing sent to serve");
}

#[test]
fn esc_closes_an_open_dialog_without_interrupting_the_turn() {
    let esc = || crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let interrupted = |s: &Serve| s.sent.iter().any(|l| l.contains("\"interrupt\""));
    let cases: Vec<(&str, fn(&mut App))> = vec![
        ("todo", |a| {
            a.stream = "?choice\n1. 甲\n2. 乙\n另外 ?suggest 补测试".into();
            a.commit_stream();
            a.choices = None;
            a.todo_manage = true;
        }),
        ("choices", |a| {
            a.stream = "?choice\n1. 甲\n2. 乙".into();
            a.commit_stream();
        }),
        ("picker", |a| a.open_mode_picker()),
        ("slash popup", |a| {
            a.input = "/mo".chars().collect();
            a.cursor = a.input.len();
            a.refresh_popup();
            assert!(a.popup.is_some());
        }),
        ("queue", |a| a.queue_manage = true),
        ("problems", |a| a.problems_manage = true),
        ("background", |a| a.background_manage = true),
        ("history popup", |a| {
            a.push_user("第一问");
            a.open_history();
            assert!(a.popup.is_some());
        }),
        ("prompt menu", |a| a.prompt_menu = Some(0)),
    ];
    for (name, open) in cases {
        let mut app = App::new();
        let mut serve = Serve::mock();
        open(&mut app);
        app.busy = true;
        app.key(esc(), &mut serve);
        assert!(
            !interrupted(&serve),
            "{name}: the first Esc must only close the dialog"
        );
        assert!(
            !app.todo_manage
                && app.picker.is_none()
                && app.popup.is_none()
                && !app.queue_manage
                && !app.problems_manage
                && !app.background_manage
                && app.prompt_menu.is_none()
                && (app.choices.is_none() || app.choices_collapsed),
            "{name}: the dialog is still open"
        );
        // nothing open any more: the next Esc interrupts
        app.key(esc(), &mut serve);
        assert!(interrupted(&serve), "{name}: the second Esc interrupts");
    }
}

#[test]
fn todo_with_text_adds_a_note_without_opening_the_manager() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "要现在提交吗？\n?choice\n1. 提交\n2. 再看看".into();
    app.commit_stream();
    // `/todo <text>`: a note goes in ahead of the model's items, and the prompt stays
    // yours — recording is not managing
    app.run_slash("/todo 给 tango 加星标", &mut serve);
    assert!(!app.todo_manage, "adding a note does not open the manager");
    app.run_slash("/todo", &mut serve);
    assert!(app.todo_manage);
    assert_eq!(app.todo_sel, 0);
    assert!(
        matches!(&app.todos[0].kind, TodoKind::Note { text, done: false } if text == "给 tango 加星标"),
        "notes come first"
    );
    assert_eq!(
        app.todos.len(),
        2,
        "the choice is still there: the list shows all of it"
    );
    assert!(
        serve.sent.is_empty(),
        "adding a note sends nothing to the model"
    );
    // the same text twice is not added again
    app.run_slash("/todo 给 tango 加星标", &mut serve);
    assert_eq!(app.todos.len(), 2);
    // a second note goes after open notes; enter ticks the selected one
    app.run_slash("/todo 回复邮件", &mut serve);
    assert_eq!(app.todo_sel, 1, "the manager follows the newest note");
    let note = |a: &App, i: usize| match &a.todos[i].kind {
        TodoKind::Note { text, done } => (text.clone(), *done),
        _ => unreachable!(),
    };
    assert_eq!(note(&app, 0), ("给 tango 加星标".into(), false));
    assert_eq!(note(&app, 1), ("回复邮件".into(), false));
    app.key(KeyCode::Char('x').into(), &mut serve);
    assert!(serve.sent.is_empty(), "completing is local");
    assert_eq!(
        app.todos.len(),
        2,
        "a finished note leaves the list (the choice stays)"
    );
    assert_eq!(note(&app, 0), ("给 tango 加星标".into(), false));
    // d deletes the selected note and leaves the rest
    app.run_slash("/todo 回复邮件", &mut serve);
    app.key(KeyCode::Char('d').into(), &mut serve);
    assert_eq!(app.todos.len(), 2);
    assert_eq!(note(&app, 0), ("给 tango 加星标".into(), false));
    // bare /todo closes; bare again reopens with everything still there
    app.run_slash("/todo", &mut serve);
    assert!(!app.todo_manage);
    app.run_slash("/todo", &mut serve);
    assert!(app.todo_manage && app.todos.len() == 2);
    // a new prompt does not retire notes (only heuristic questions retire)
    app.submit_text(&mut serve, "别的事".into(), vec![]);
    assert!(
        app.todos
            .iter()
            .any(|t| matches!(t.kind, TodoKind::Note { .. }))
    );
}

#[test]
fn a_todo_worked_during_a_turn_queues_under_its_own_words() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/todo 修复登录 bug", &mut serve);
    app.run_slash("/todo", &mut serve);
    app.busy = true;
    let n = serve.sent.len();
    app.key(KeyCode::Enter.into(), &mut serve);
    assert_eq!(serve.sent.len(), n, "a running turn is not overwritten");
    let q = &app.local_queue[0];
    assert_eq!(
        q.label.as_deref(),
        Some("修复登录 bug"),
        "the queue shows the note"
    );
    assert!(q.text.contains("?done"));
    // the turn ends: the queued to-do goes out with the instruction, shown as the note
    app.busy = false;
    app.turn_over(&mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert!(sent["text"].as_str().unwrap().contains("?done"));
    assert_eq!(sent["display"], "修复登录 bug");
}

#[test]
fn enter_on_a_note_works_on_it_and_done_is_judged_by_the_model() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/todo 修复登录 bug", &mut serve);
    app.run_slash("/todo", &mut serve);
    assert!(app.todo_manage);
    // Enter sends the note as a prompt, but it STAYS in the list while it is worked
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "prompt");
    let text = sent["text"].as_str().unwrap();
    assert!(
        text.starts_with("修复登录 bug"),
        "the note's words lead: {text}"
    );
    assert!(
        text.contains("?done"),
        "the prompt asks for a ?done judgement: {text}"
    );
    assert_eq!(app.todos.len(), 1, "the note stays while it is worked");
    assert_eq!(app.working_todo.as_deref(), Some("修复登录 bug"));
    // the model's reply carries ?done only when the work is really finished → it leaves
    app.stream = "改好了，测试通过。?done".into();
    app.commit_stream();
    assert!(
        app.todos.is_empty(),
        "?done takes the finished note off the list"
    );
    assert!(app.working_todo.is_none());
    assert!(app.lines.iter().any(|l| l.text.contains("待办完成")));
    // a reply WITHOUT ?done keeps the note (work not finished)
    app.run_slash("/todo 写回归测试", &mut serve);
    app.key(KeyCode::Enter.into(), &mut serve);
    assert_eq!(app.todos.len(), 1);
    // commit_stream consumed the verdict, but the first turn is still busy. The
    // second note must not own a verdict until its queued prompt actually runs.
    assert!(app.working_todo.is_none());
    assert_eq!(app.local_queue[0].todo.as_deref(), Some("写回归测试"));
    app.busy = false;
    app.turn_over(&mut serve);
    app.stream = "先做了一半，还差边界情况。".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 1, "no ?done → still on the list");
    assert_eq!(app.working_todo.as_deref(), Some("写回归测试"));
    // x completes a note manually (a fallback, local, sends nothing) and removes it —
    // but only while the /todo manager is open; with the queue manager up (busy Enter
    // opened it over the to-do list) x is a keystroke for the box, and esc first
    // closes whatever list is open
    app.key(KeyCode::Esc.into(), &mut serve);
    app.run_slash("/todo", &mut serve);
    let before = serve.sent.len();
    app.key(KeyCode::Char('x').into(), &mut serve);
    assert_eq!(serve.sent.len(), before, "x is local");
    assert!(app.todos.is_empty(), "a completed note does not linger");
}

#[test]
fn todo_notes_survive_a_new_app_and_follow_the_directory() {
    let dir = std::env::temp_dir().join(format!("tango-todo-notes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("a")).unwrap();
    std::fs::create_dir_all(dir.join("b")).unwrap();
    let note_texts = |a: &App| {
        a.todos
            .iter()
            .filter_map(|t| match &t.kind {
                TodoKind::Note { text, done } => Some((text.clone(), *done)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    // first app: notes for directory a, and one for b
    let mut app = App::new();
    app.notes_home = Some(dir.clone());
    app.serve_cwd = Some(dir.join("a"));
    let mut serve = Serve::mock();
    app.run_slash("/todo 甲一", &mut serve);
    app.run_slash("/todo 甲二", &mut serve);
    app.run_slash("/todo", &mut serve); // the manager is where keys act on a row
    app.key(KeyCode::Char('x').into(), &mut serve); // 甲二 done → gone
    app.serve_cwd = Some(dir.join("b"));
    app.run_slash("/todo 乙一", &mut serve);
    // a fresh app in a sees a's notes as they were left (open first, done after)
    let mut again = App::new();
    again.notes_home = Some(dir.clone());
    again.serve_cwd = Some(dir.join("a"));
    again.load_notes();
    assert_eq!(
        note_texts(&again),
        vec![("甲一".to_string(), false)],
        "done notes never come back"
    );
    // deleting the last note removes the directory's entry instead of leaving []
    again.run_slash("/todo", &mut Serve::mock()); // open the list
    again.key(KeyCode::Char('d').into(), &mut Serve::mock());
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("todos.json")).unwrap()).unwrap();
    assert!(saved.get(dir.join("a").to_str().unwrap()).is_none());
    assert!(
        saved.get(dir.join("b").to_str().unwrap()).is_some(),
        "b's notes untouched"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_completed_note_leaves_the_list_and_the_file() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let dir = std::env::temp_dir().join("tango-todo-done-gone");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    app.notes_home = Some(dir.clone());
    app.run_slash("/todo 买牛奶", &mut serve);
    app.run_slash("/todo", &mut serve);
    assert_eq!(app.todos.len(), 1);
    app.key(KeyCode::Char('x').into(), &mut serve);
    assert!(
        app.todos.is_empty(),
        "done notes do not linger struck through"
    );
    let saved = std::fs::read_to_string(dir.join("todos.json")).unwrap_or_default();
    assert!(
        !saved.contains("买牛奶"),
        "the file forgets it too: {saved}"
    );
    // a fresh app in the same directory does not revive it
    let mut again = App::new();
    again.notes_home = Some(dir.clone());
    again.serve_cwd = app.serve_cwd.clone();
    again.load_notes();
    assert!(again.todos.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn todo_manage_is_fully_keyboard_driven() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "改好了。?choice\n1. 提交\n2. 再看看\n另外 ?suggest 顺手补个回归测试".into();
    app.commit_stream();
    let suggest = app
        .todos
        .iter()
        .position(|t| matches!(t.kind, TodoKind::Suggest { .. }))
        .unwrap();
    app.run_slash("/todo", &mut serve);
    let key = |app: &mut App, serve: &mut Serve, c: KeyCode| app.key(c.into(), serve);
    // typing goes to the dialog, not the input box
    key(&mut app, &mut serve, KeyCode::Char('x'));
    assert!(app.input.is_empty(), "the dialog is modal");
    // ↓/↑ move and clamp; a digit jumps to that row
    key(&mut app, &mut serve, KeyCode::Down);
    key(&mut app, &mut serve, KeyCode::Down);
    assert_eq!(app.todo_sel, 1, "clamped to the last row");
    key(&mut app, &mut serve, KeyCode::Up);
    assert_eq!(app.todo_sel, 0);
    key(
        &mut app,
        &mut serve,
        KeyCode::Char(char::from(b'1' + suggest as u8)),
    );
    assert_eq!(app.todo_sel, suggest);
    // enter on a suggestion runs it (the row's first button)
    key(&mut app, &mut serve, KeyCode::Enter);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["text"], "请执行这条建议：顺手补个回归测试");
    assert_eq!(app.todos.len(), 1);
    assert_eq!(app.todo_sel, 0, "selection follows the shorter list");
    // the hint's "d 忽略" is a button too: clicking it drops the selected row
    let mut term = Terminal::new(TestBackend::new(100, 20)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let d = app
        .hint_buttons
        .iter()
        .find(|(_, k)| k.code == KeyCode::Char('d'))
        .map(|(r, _)| *r)
        .expect("d has a hint button");
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: d.x,
            row: d.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    assert!(app.todos.is_empty());
    assert!(
        !app.todo_manage,
        "dropping the last row closes the now-empty manager"
    );
    // enter on a choice re-opens its panel and closes the dialog
    app.stream = "要现在提交吗？\n?choice\n1. 提交\n2. 再看看".into();
    app.commit_stream();
    app.submit_text(&mut serve, "别的事".into(), vec![]);
    app.run_slash("/todo", &mut serve);
    key(&mut app, &mut serve, KeyCode::Enter);
    assert!(app.choices.is_some() && !app.todo_manage);
}

#[test]
fn todo_manage_buttons_run_drop_expand() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "改好了。?choice\n1. 提交\n2. 再看看\n另外 ?suggest 顺手补个回归测试".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 2);
    app.run_slash("/todo", &mut serve);
    assert!(app.todo_manage);
    {
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }
    // the suggestion's [执行] — find it by action kind, not row order
    let (run1, _): (Rect, TodoAction) = app
        .todo_buttons
        .iter()
        .find(|(_, act)| matches!(act, TodoAction::Run(_)))
        .cloned()
        .unwrap();
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(MouseButton::Left),
            column: run1.x + 2,
            row: run1.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "prompt");
    assert_eq!(sent["text"], "请执行这条建议：顺手补个回归测试");
    assert_eq!(app.todos.len(), 1, "acted-on suggestion retires");

    // drop the remaining choice (its Drop button carries the choice's index);
    // the dialog stays open after a button click, so just redraw
    let choice_idx = app
        .todos
        .iter()
        .position(|t| matches!(&t.kind, TodoKind::Choice { .. }))
        .unwrap();
    {
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }
    let (drop0, _): (Rect, TodoAction) = app
        .todo_buttons
        .iter()
        .find(|(_, act)| *act == TodoAction::Drop(choice_idx))
        .cloned()
        .unwrap();
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(MouseButton::Left),
            column: drop0.x + 2,
            row: drop0.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    assert!(app.todos.is_empty(), "dismissed choice retires");
    assert!(
        !app.todo_manage,
        "dropping the last row closes the now-empty manager"
    );

    // expand re-opens a parked choice's panel
    app.stream = "要现在提交吗？\n?choice\n1. 提交\n2. 再看看".into();
    app.commit_stream();
    app.submit_text(&mut serve, "别的事".into(), vec![]);
    assert!(app.choices.is_none());
    app.expand_choice(0);
    let c = app.choices.as_ref().expect("panel re-opened from todo");
    let labels: Vec<&str> = c.options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(labels, vec!["提交", "再看看"]);
}

#[test]
fn model_picker_groups_by_platform_with_free_first() {
    use ratatui::{Terminal, backend::TestBackend};

    let mut app = App::new();
    let item = |id: &str, group: &str, current: bool| PickItem {
        id: id.into(),
        label: id.into(),
        note: String::new(),
        warn: false,
        current,
        group: group.into(),
    };
    // serve sends models pre-ordered: virtual "free" platform first, then sources
    app.picker = Some(Picker::new(
        PickerKind::Model,
        vec![
            item("x/free-a", "free", false),
            item("tknet/m1", "tknet", true),
            item("opencode/m2", "opencode", false),
        ],
    ));
    let mut terminal = Terminal::new(TestBackend::new(72, 20)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let text: String = (0..20)
        .map(|y| (0..72).map(|x| buffer[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("── free ──"), "free header rendered");
    assert!(text.contains("── tknet ──"), "tknet header rendered");
    assert!(text.contains("── opencode ──"), "opencode header rendered");
    let p = app.picker.as_ref().unwrap();
    assert_eq!(
        p.sel, 1,
        "selection lands on the current model, not a header"
    );
    assert_eq!(
        p.filtered_items().len(),
        3,
        "headers are not selectable items"
    );
    assert_eq!(
        app.picker_rows,
        vec![None, Some(0), None, Some(1), None, Some(2)],
        "mouse row map: header rows are None"
    );
    // filtering keeps only the matching group's header
    app.picker.as_mut().unwrap().query = "opencode".into();
    app.picker.as_mut().unwrap().sel = 0;
    let mut terminal = Terminal::new(TestBackend::new(72, 20)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let text: String = (0..20)
        .map(|y| (0..72).map(|x| buffer[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("── opencode ──"));
    assert!(
        !text.contains("── tknet ──"),
        "filtered-out group header gone"
    );
    assert_eq!(app.picker_rows, vec![None, Some(0)]);
}

#[test]
fn pinned_prompt_shows_while_busy_and_recap_lands_on_completion() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.input = "帮我优化数据库查询性能的问题".chars().collect();
    app.cursor = app.input.len();
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    assert!(app.busy);
    assert_eq!(
        app.current_prompt.as_deref(),
        Some("帮我优化数据库查询性能的问题")
    );
    let spans = app.status_spans(200);
    let text: String = spans.iter().map(|s| s.content.to_string()).collect();
    assert!(
        text.contains("▶ 帮我优化数据库查询性能的问题"),
        "pinned in status: {text}"
    );

    // turn completes: recap line from the answer's first line, pin context ends
    app.stream = "已将慢查询加了索引，延迟从 2s 降到 50ms。另外把连接池从 10 调到 50，并给 orders 表的 user_id 和 created_at 建了联合索引，另外把连接池从 10 调到 50，并给 orders 表的 user_id 和 created_at 建了联合索引，另外把连接池从 10 调到 50，并给 orders 表的 user_id 和 created_at 建了联合索引，结尾在这里\n细节略".into();
    app.commit_stream();
    app.frame(
        json!({"type": "result", "id": app.prompt_id, "ok": true, "data": {}}),
        &mut serve,
    );
    assert!(!app.busy);
    assert!(
        app.lines.iter().any(
            |l| l.text.contains("✓ 本轮：已将慢查询加了索引") && l.text.ends_with("结尾在这里")
        ),
        "auto recap pushed, whole first line however long"
    );
    assert!(
        !app.lines.iter().any(
            |l| (l.text.contains("✓ 本轮：") || l.text.contains("This turn:"))
                && l.text.contains("细节略")
        ),
        "only the first line"
    );
    // pinned prompt span stops showing after completion
    let spans2 = app.status_spans(200);
    let text2: String = spans2.iter().map(|s| s.content.to_string()).collect();
    assert!(
        !text2.contains("▶ 帮我优化"),
        "pin cleared after completion: {text2}"
    );
}

/// A turn whose final reply had no answer text (only reasoning) must not repeat the
/// previous reply's first line as "This turn": it says there was no answer text instead.
#[test]
fn recap_says_no_answer_text_when_the_turn_produced_none() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let enter = || crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    // turn 1: a normal answer
    app.input = "第一问".chars().collect();
    app.cursor = app.input.len();
    app.key(enter(), &mut serve);
    app.frame(
        json!({"type": "stream", "event": {"type": "text", "delta": "old answer"}}),
        &mut serve,
    );
    app.frame(
        json!({"type": "message", "message": {"role":"assistant",
                "content":[{"type":"text","text":"old answer"}],"stopReason":"stop"}}),
        &mut serve,
    );
    app.frame(
        json!({"type": "result", "id": app.prompt_id, "ok": true, "data": {}}),
        &mut serve,
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("✓ 本轮：old answer")),
        "turn 1 recaps its own answer"
    );

    // turn 2: the model sends only reasoning (no answer text, no tool call)
    app.input = "第二问".chars().collect();
    app.cursor = app.input.len();
    app.key(enter(), &mut serve);
    app.frame(
        json!({"type": "stream", "event": {"type": "thinking", "delta": "hmm only thinking"}}),
        &mut serve,
    );
    app.frame(
        json!({"type": "message", "message": {"role":"assistant",
                "content":[{"type":"thinking","text":"hmm only thinking"}],"stopReason":"stop"}}),
        &mut serve,
    );
    app.frame(
        json!({"type": "result", "id": app.prompt_id, "ok": true, "data": {}}),
        &mut serve,
    );

    let last = app
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .filter(|t| t.contains("本轮") || t.contains("This turn"))
        .last()
        .unwrap_or("");
    assert!(
        last.contains("没有正文") || last.contains("no answer text"),
        "the empty turn says so instead of borrowing the old line: {last}"
    );
    assert_eq!(
        app.lines
            .iter()
            .filter(|l| l.text.contains("✓ 本轮：old answer"))
            .count(),
        1,
        "the previous reply's recap is not repeated"
    );
}

#[test]
fn queued_prompts_send_in_order_and_interrupt_keeps_the_queue() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    for text in ["第二个问题", "第三个问题"] {
        app.input = text.chars().collect();
        app.cursor = app.input.len();
        app.key(
            crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut serve,
        );
    }
    assert_eq!(app.local_queue.len(), 2);

    // turn 1 finishes → head auto-sends
    app.frame(
        json!({"type": "result", "id": app.prompt_id, "ok": true, "data": {}}),
        &mut serve,
    );
    assert_eq!(serve.sent.len(), 1);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["text"], "第二个问题");

    // ctrl+c interrupts the CURRENT turn only — the queue survives
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        &mut serve,
    );
    let interrupt: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(interrupt["cmd"], "interrupt");
    assert_eq!(
        app.local_queue,
        vec![QueuedPrompt::text_only("第三个问题")],
        "queue survives"
    );
    assert!(app.lines.iter().any(|l| l.text.contains("排队保留 1 条")));
}

/// A turn runs: a model switch is a state op and goes out at once; the commands serve keeps
/// for after the turn are named and held, then sent in the order typed — one that starts a
/// turn of its own makes the rest wait for that turn
#[test]
fn held_slash_commands_wait_for_the_turn_and_run_when_it_ends() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.run_slash("/model glm-5.4", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "set_model", "mid-turn, not held");
    assert_eq!(sent["modelId"], "glm-5.4");
    // the reply lands while the turn still runs: the status bar shows the new model
    app.frame(
            json!({"type": "result", "id": sent["id"], "ok": true, "data": {"model": "zhipu-plan/glm-5.4", "effort": "off", "efforts": []}}),
            &mut serve,
        );
    assert!(app.busy);
    assert_eq!(app.model, "zhipu-plan/glm-5.4");
    app.run_slash("/share list", &mut serve);
    assert_eq!(
        serve.sent.len(),
        2,
        "/share list reads the brief queue: at once"
    );

    // the ones that need the turn over are said and kept, not sent
    for cmd in [
        "/compact",
        "/btw why?",
        "/review src/",
        "/share abc123 next: add tests",
    ] {
        app.run_slash(cmd, &mut serve);
    }
    assert_eq!(
        serve.sent.len(),
        2,
        "nothing held goes out while the turn runs"
    );
    assert_eq!(
        app.deferred,
        vec![
            "/compact",
            "/btw why?",
            "/review src/",
            "/share abc123 next: add tests"
        ]
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("⏳ /compact 等当前回合结束后执行"))
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("⏳ /review 等当前回合结束后执行"))
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("⏳ /share 等当前回合结束后执行"))
    );

    // the turn ends: /compact goes out, /btw opens its turn — /review and /share wait again
    app.frame(
        json!({"type": "result", "id": app.prompt_id, "ok": true, "data": {}}),
        &mut serve,
    );
    let cmds = |serve: &Serve, from: usize| -> Vec<String> {
        serve.sent[from..]
            .iter()
            .map(|s| {
                serde_json::from_str::<Value>(s).unwrap()["cmd"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            // the idle rule's git_state refresh rides along on every turn end
            .filter(|c| c != "git_state")
            .collect()
    };
    assert_eq!(cmds(&serve, 2), ["compact", "btw"]);
    assert!(app.busy, "the side question runs as a turn");
    assert_eq!(
        app.deferred,
        vec!["/review src/", "/share abc123 next: add tests"]
    );
    let btw = serde_json::from_str::<Value>(&serve.sent.last().unwrap()).unwrap()["id"].clone();
    app.frame(
        json!({"type": "result", "id": btw, "ok": true, "data": {"text": "because"}}),
        &mut serve,
    );
    assert_eq!(cmds(&serve, 4), ["review"]);
    assert!(app.busy, "/review runs as a turn");
    assert_eq!(app.deferred, vec!["/share abc123 next: add tests"]);
    app.frame(
        json!({"type": "result", "id": app.prompt_id, "ok": true, "data": {}}),
        &mut serve,
    );
    assert_eq!(cmds(&serve, 5), ["handoff"]);
    assert!(app.deferred.is_empty());
    assert!(!app.busy);
}

/// /commit-push during a turn is a prompt like any other: queued, not sent over the running one
#[test]
fn commit_push_while_a_turn_runs_queues_like_enter() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.run_slash("/commit-push", &mut serve);
    assert!(
        serve.sent.is_empty(),
        "no second prompt over the running one"
    );
    assert_eq!(app.local_queue.len(), 1);
    assert!(
        !app.lines.iter().any(|l| l.text.contains("已排队")),
        "the panel is the queue surface, no chat line"
    );
    app.frame(
        json!({"type": "result", "id": app.prompt_id, "ok": true, "data": {}}),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(
        &serve
            .sent
            .iter()
            .find(|s| s.contains("\"cmd\":\"prompt\""))
            .expect("the prompt went out"),
    )
    .unwrap();
    assert_eq!(sent["cmd"], "prompt");
    assert_eq!(sent["text"], COMMIT_PUSH_PROMPT);
    // idle: it goes out at once
    app.frame(
        json!({"type": "result", "id": app.prompt_id, "ok": true, "data": {}}),
        &mut serve,
    );
    app.run_slash("/commit-pr", &mut serve);
    let prompts = serve
        .sent
        .iter()
        .filter(|s| s.contains("\"cmd\":\"prompt\""))
        .count();
    assert_eq!(
        prompts, 2,
        "exactly the two prompts; the rest is the git_state refresh"
    );
    assert!(app.local_queue.is_empty());
}

/// A command serve keeps for after the running turn, sent by an arm that is not in
/// WAITS_FOR_TURN, is the silent-wait bug again: every such arm is named there
#[test]
fn every_command_serve_holds_mid_turn_is_named_in_waits_for_turn() {
    // serve's immediate lane: the IMMEDIATE list, plus the `[..].contains(&n)` lists its
    // dispatcher tests a command against before queueing it behind the running turn
    let rust = include_str!("../../../../crates/tango-core/src/serve.rs");
    let list = |src: &str, open: &str, close: &str| -> Vec<String> {
        src.split(open)
            .nth(1)
            .and_then(|s| s.split(close).next())
            .map(|set| {
                set.split(|c| c == ',' || c == '\n')
                    .map(str::trim)
                    .filter(|s| s.starts_with('"'))
                    .map(|s| s.trim_matches('"').to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut immediate: BTreeSet<String> = list(rust, "const IMMEDIATE: &[&str] = &[", "];")
        .into_iter()
        .collect();
    assert!(
        immediate.contains("models"),
        "parsed serve's immediate lane: {immediate:?}"
    );
    for (i, _) in rust.match_indices("].contains(&n)") {
        let start = rust[..i]
            .rfind('[')
            .expect("the list a dispatcher tests a command against");
        immediate.extend(list(&rust[start..], "[", "]"));
    }
    // dispatched on their own path before the immediate lane
    let own = [
        "supplement",
        "editlast",
        "shutdown",
        "interrupt",
        "permission",
        "prompt",
        "rewind",
        "undo",
        "redo",
        "fork",
        "branch",
        "tree",
    ];
    let body = SLASH_SOURCE;
    for h in WAITS_FOR_TURN {
        assert!(
            body.contains(&format!("\"{h}\"")),
            "{h} is in WAITS_FOR_TURN but run_slash does not handle it"
        );
    }
    for (heads, cmds) in arm_commands() {
        let held: Vec<&String> = cmds
            .iter()
            .filter(|c| !immediate.contains(c.as_str()) && !own.contains(&c.as_str()))
            .collect();
        if held.is_empty() {
            continue;
        }
        assert!(
            heads.iter().any(|h| WAITS_FOR_TURN.contains(&h.as_str())),
            "{heads:?} send {held:?}, which serve keeps for after the running turn — name the command in WAITS_FOR_TURN, or move it into serve's IMMEDIATE set"
        );
    }
}

#[test]
fn ime_switch_policy() {
    // already ABC/US → no switch
    assert!(!ime_should_switch("com.apple.keylayout.ABC"));
    assert!(!ime_should_switch("com.apple.keylayout.US"));
    // CJK IMEs and layouts → switch
    assert!(ime_should_switch("com.tencent.inputmethod.wetype.pinyin"));
    assert!(ime_should_switch("im.rime.inputmethod.Squirrel.Hans"));
}

#[test]
fn ime_state_round_trip_is_guarded_in_tests() {
    let mut app = App::new();
    app.ime_restore = Some("com.tencent.inputmethod.wete.pinyin".into());
    app.ime_for_dialog(); // cfg(test) → no system call, no state change beyond guard
    assert_eq!(
        app.ime_restore.as_deref(),
        Some("com.tencent.inputmethod.wete.pinyin"),
        "tests never touch the real IME"
    );
    app.ime_restore_prev(); // cfg(test) → clears only
    assert!(app.ime_restore.is_none());
}
