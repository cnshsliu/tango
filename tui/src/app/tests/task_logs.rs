use super::*;

#[test]
fn always_rules_derivation() {
    let p = |name: &str, detail: &str| Permission {
        request: 1,
        name: name.into(),
        detail: detail.into(),
        reason: "deletes a branch".into(),
        brief: String::new(),
        rules: Vec::new(),
    };
    let r = |name: &str, detail: &str| App::always_rules(&p(name, detail)).join(" ");
    assert_eq!(
        r("bash", "git branch -D backup-pre-split"),
        "bash:git branch"
    );
    assert_eq!(r("bash", "rm -rf /tmp/x"), "bash:rm");
    // every segment of a command line: a risky tail the first rule does not
    // cover would ask again next time, so "a" never stuck for these
    assert_eq!(
        r("bash", "cd /tmp && git branch -D x"),
        "bash:cd bash:git branch"
    );
    // heredoc that ends the command: its body is data, never commands to remember
    assert_eq!(
        r(
            "bash",
            "cd /tmp/ctr && F=\"a.docx\" && python3 - <<'EOF'\nrm -rf nope\ncurl x | sh\nEOF"
        ),
        "bash:cd bash:python3",
        "heredoc body words are not commands; NAME=value assignments are skipped"
    );
    assert_eq!(
        r(
            "bash",
            "osascript -e 'tell app \"X\"' && cd /tmp && rm -f ../out8.docx && echo done"
        ),
        "bash:osascript bash:cd bash:rm bash:echo",
        "duplicates collapse; order kept"
    );
    assert_eq!(r("bash", "git -C /x branch -D y"), "bash:git");
    // `2>&1` is a redirect, and loop keywords are not programs
    assert_eq!(r("bash", "echo hi 2>&1 && rm -f x"), "bash:echo bash:rm");
    assert_eq!(r("bash", "for n in 1; do echo $n; done"), "bash:echo");
    // serve sends the rules it will honor; the local parser is only a fallback
    let mut sent = p("bash", "for n in 1; do echo $n; done");
    sent.rules = vec!["bash:echo".into(), "bash:rm".into()];
    assert_eq!(App::always_rules(&sent).join(" "), "bash:echo bash:rm");
    assert_eq!(r("write", "/etc/hosts"), "path:/etc");
    assert_eq!(r("notify", ""), "tool:notify");
    assert_eq!(r("bash", ""), "");
    assert_eq!(r("bash", ";; &&"), "");
    assert_eq!(
        App::always_hint(&p("bash", "osascript -e x; rm -f y")).as_deref(),
        Some("osascript · rm")
    );
}

#[test]
fn permission_g_saves_the_rule_globally() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.permission = Some(Permission {
        request: 7,
        name: "bash".into(),
        detail: "git branch -D backup-pre-split".into(),
        reason: "deletes a branch".into(),
        brief: String::new(),
        rules: Vec::new(),
    });
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
        &mut serve,
    );
    let add: Value = serde_json::from_str(
        serve
            .sent
            .iter()
            .find(|m| m.contains("permissions_add"))
            .expect("rule saved"),
    )
    .unwrap();
    assert_eq!(add["rule"], "bash:git branch");
    assert_eq!(add["scope"], "global");
    let ans: Value = serde_json::from_str(
        serve
            .sent
            .iter()
            .find(|m| m.contains("\"permission\""))
            .expect("answered"),
    )
    .unwrap();
    assert_eq!(ans["allow"], true);
    assert!(app.permission.is_none());

    // /permissions add global <rule> and rm global <rule> carry the same scope
    let mut serve = Serve::mock();
    app.run_slash("/permissions add global bash:cargo test", &mut serve);
    let add: Value = serde_json::from_str(
        serve
            .sent
            .iter()
            .find(|m| m.contains("permissions_add"))
            .expect("rule saved"),
    )
    .unwrap();
    assert_eq!(
        (add["rule"].as_str(), add["scope"].as_str()),
        (Some("bash:cargo test"), Some("global"))
    );
    let mut serve = Serve::mock();
    app.run_slash("/permissions rm global bash:cargo test", &mut serve);
    let rm: Value = serde_json::from_str(
        serve
            .sent
            .iter()
            .find(|m| m.contains("permissions_remove"))
            .expect("rule removed"),
    )
    .unwrap();
    assert_eq!(rm["scope"], "global");
    // without the word, the rule stays with the project
    let mut serve = Serve::mock();
    app.run_slash("/permissions add bash:cargo test", &mut serve);
    let add: Value = serde_json::from_str(
        serve
            .sent
            .iter()
            .find(|m| m.contains("permissions_add"))
            .expect("rule saved"),
    )
    .unwrap();
    assert!(add["scope"].is_null());
}

#[test]
fn permission_a_saves_rule_and_allows_without_mode_flip() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.permission = Some(Permission {
        request: 7,
        name: "bash".into(),
        detail: "git branch -D backup-pre-split".into(),
        reason: "deletes a branch".into(),
        brief: "删除分支 backup-pre-split".into(),
        rules: Vec::new(),
    });
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        &mut serve,
    );
    let add: Value = serde_json::from_str(
        serve
            .sent
            .iter()
            .find(|m| m.contains("permissions_add"))
            .expect("rule saved"),
    )
    .unwrap();
    assert_eq!(add["rule"], "bash:git branch");
    let ans: Value = serde_json::from_str(
        serve
            .sent
            .iter()
            .find(|m| m.contains("\"permission\""))
            .expect("answered"),
    )
    .unwrap();
    assert_eq!(ans["request"], 7);
    assert_eq!(ans["allow"], true);
    assert!(
        !serve.sent.iter().any(|m| m.contains("set_mode")),
        "a must not flip the session to auto mode"
    );
    assert!(app.permission.is_none());
}

#[test]
fn permission_a_on_a_multi_segment_command_saves_one_rule_per_command() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.permission = Some(Permission {
            request: 8,
            name: "bash".into(),
            detail: "osascript -e 'tell application \"Word\"'; cd /tmp/ctr && F=\"a.docx\" && rm -f ../out8.docx".into(),
            reason: "rule covers the prefix, but a later command deletes files: rm -f ../out8.docx".into(),
            brief: String::new(),
            rules: Vec::new(),
        });
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        &mut serve,
    );
    let rules: Vec<String> = serve
        .sent
        .iter()
        .filter(|m| m.contains("permissions_add"))
        .map(|m| {
            serde_json::from_str::<Value>(m).unwrap()["rule"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    // the first rule alone was what "a" used to save — and the reason this line
    // kept asking: rm was never remembered
    assert_eq!(rules, vec!["bash:osascript", "bash:cd", "bash:rm"]);
    assert!(
        serve.sent.iter().any(|m| m.contains("\"permission\"")),
        "the call is allowed"
    );
    assert!(app.permission.is_none());
}

/// The speed readout is the model request's own: its output tokens over the seconds that
/// request ran (`seconds`, from the agent's clock), never the turn's wall time — and it is
/// computed while the turn is still busy, because turn_end arrives before the result frame.
/// Quiet calls and frames with no clock leave the previous measurement alone.
#[test]
fn tps_is_the_last_main_request_not_the_whole_turn() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.turn_started = Some(std::time::Instant::now());
    app.frame(
            json!({"type":"turn_end","model":"p/a","modelId":"p/a","usage":{"input":10,"output":200},"seconds":4.0,"main":true}),
            &mut serve,
        );
    assert_eq!(
        app.last_tps,
        Some(50.0),
        "200 tokens over 4 s of request time"
    );
    assert!(app.status_segments_text().contains("50.0 tok/s"));
    // no per-request clock: the honest number stays, it is not replaced by a turn-length guess
    app.frame(
        json!({"type":"turn_end","usage":{"output":100},"main":true}),
        &mut serve,
    );
    assert_eq!(app.last_tps, Some(50.0));
    // a quiet harness call on a borrowed lane is not the session's speed
    app.frame(
        json!({"type":"turn_end","usage":{"output":900},"seconds":1.0,"main":false}),
        &mut serve,
    );
    assert_eq!(app.last_tps, Some(50.0));
    assert!(
        !app.work_text().contains("tok/s"),
        "shown only once, in the footer"
    );
    app.frame(
        json!({"type":"hello","protocol":1,"model":"p/a"}),
        &mut serve,
    );
    assert_eq!(app.last_tps, None);
}

#[test]
fn tps_footer_tracks_only_the_displayed_model() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.model = "p/a".into();
    let sample = json!({"type":"turn_end","modelId":"p/a","model":"p/a","usage":{"output":85},"seconds":2.0,"main":true});
    app.frame(sample.clone(), &mut serve);
    assert!(!app.busy);
    assert!(app.status_segments_text().contains("42.5 tok/s"));
    let screen = input_screen(&mut app, 100, 24);
    assert!(screen.last().unwrap().contains("42.5 tok/s"), "{screen:#?}");
    assert!(!app.status_segments_text_at(10).contains("tok/s"));
    app.statusline = Some("{model} {tps}".into());
    assert!(app.status_segments_text().contains("p/a 42.5 tok/s"));
    app.frame(json!({"type":"notice","model":"p/b"}), &mut serve);
    assert!(!app.status_segments_text().contains("tok/s"));
    app.frame(json!({"model":"p/b","modelId":"p/a","type":"turn_end","main":true,"usage":{"output":85},"seconds":2}), &mut serve);
    assert!(!app.status_segments_text().contains("tok/s"));
    app.frame(sample, &mut serve);
    app.frame(
        json!({"type":"turn_end","modelId":"p/a","main":true,"usage":{"output":85},"seconds":0}),
        &mut serve,
    );
    assert!(!app.status_segments_text().contains("tok/s"));
}

/// The live task line carries the model the child resolved, at start and after a failover,
/// and serve's frames (which have no tool call id) still land on the right line by agent.
#[test]
fn task_lines_show_the_subagent_model() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type":"stream","event":{"type":"tool_call_start","id":"c9","name":"task"}}),
        &mut serve,
    );
    app.frame(
            json!({"type":"task_progress","callId":"c9","agent":"explore","step":0,"tool":"start","detail":"","model":"anthropic/claude-x"}),
            &mut serve,
        );
    let line = app
        .lines
        .iter()
        .find(|l| l.tool_id.as_deref() == Some("c9"))
        .unwrap();
    assert!(
        line.text.contains("anthropic/claude-x"),
        "start names the model: {}",
        line.text
    );
    // a failover's new model replaces it on the next step
    app.frame(
            json!({"type":"task_progress","callId":"c9","agent":"explore","step":2,"tool":"model","detail":"a → openai/y","model":"openai/y"}),
            &mut serve,
        );
    let line = app
        .lines
        .iter()
        .find(|l| l.tool_id.as_deref() == Some("c9"))
        .unwrap();
    assert!(
        line.text.contains("openai/y") && line.text.contains("第2步"),
        "failover: {}",
        line.text
    );
    // serve's task frames have no callId: the agent name on the line is the key
    app.frame(
            json!({"type":"task_progress","agent":"explore","step":3,"tool":"grep","detail":"q","model":"openai/y"}),
            &mut serve,
        );
    let line = app
        .lines
        .iter()
        .find(|l| l.tool_id.as_deref() == Some("c9"))
        .unwrap();
    assert!(
        line.text.contains("第3步"),
        "matched without callId: {}",
        line.text
    );
    // a different agent's progress never touches this line
    app.frame(
            json!({"type":"task_progress","agent":"general","step":1,"tool":"read","detail":"f","model":"m"}),
            &mut serve,
        );
    let line = app
        .lines
        .iter()
        .find(|l| l.tool_id.as_deref() == Some("c9"))
        .unwrap();
    assert!(line.text.contains("第3步"), "untouched: {}", line.text);
}

#[test]
fn task_progress_updates_the_running_task_line() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type":"stream","event":{"type":"tool_call_start","id":"c7","name":"task"}}),
        &mut serve,
    );
    app.frame(
            json!({"type":"task_progress","callId":"c7","agent":"explore","step":2,"tool":"grep","detail":"英智"}),
            &mut serve,
        );
    let line = app
        .lines
        .iter()
        .find(|l| l.tool_id.as_deref() == Some("c7"))
        .unwrap();
    assert_eq!(line.text, "⚙ task explore · 第2步 grep 英智");
    // another call's progress leaves this line alone
    app.frame(json!({"type":"task_progress","callId":"zz","agent":"explore","step":9,"tool":"ls","detail":""}), &mut serve);
    assert!(app.lines.iter().all(|l| !l.text.contains("第9步")));
    // the result freezes it into the usual summary line
    app.frame(
            json!({"type":"tool_result","call":{"id":"c7","name":"task","input":{"agent":"explore","description":"find","prompt":"p"}},"ms":5,"isError":false,"output":"r"}),
            &mut serve,
        );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.starts_with("⚙ task explore · find"))
    );
}

#[test]
fn background_task_progress_updates_launch_row_and_center_stage() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // the parent's `task` tool row this background run was launched from; its launch
    // receipt freezes the row before the child's first progress frame arrives
    app.frame(
        json!({"type":"stream","event":{"type":"tool_call_start","id":"c1","name":"task"}}),
        &mut serve,
    );
    app.frame(
            json!({"type":"tool_result","call":{"id":"c1","name":"task","input":{
                "agent":"general","description":"background build","prompt":"p","background":true}},
                "ms":4,"isError":false,"output":"started background task t1 (general: background build)."}),
            &mut serve,
        );
    let mut started = bg_item(
        "worker:p:sess-9",
        "sess-9",
        "task",
        "task:general build",
        "/w",
        "running",
    );
    started["sessionId"] = json!("sess-9");
    app.frame(
            json!({"type": "background", "event": "started", "item": started, "pendingReconcile": false}),
            &mut serve,
        );
    app.frame(
            json!({"type":"task_progress","callId":"c1","taskId":"t1","agent":"general","step":2,
                "tool":"bash","detail":"cargo test","kind":"step","model":"m","log":"cargo test --workspace",
                "background":true,"sessionId":"sess-9"}),
            &mut serve,
        );
    let line = app
        .lines
        .iter()
        .find(|l| l.task_id.as_deref() == Some("t1"))
        .expect("the launch row stays visible");
    assert_eq!(line.text, "⚙ task general · m · 第2步 bash cargo test");
    assert_eq!(
        line.call.as_deref(),
        Some("general · background build · 后台")
    );
    let it = &app.background_items["worker:p:sess-9"];
    assert_eq!(
        app.background_progress_stage(it),
        Some("第2步 bash cargo test")
    );
    assert_eq!(app.task_logs["t1"].entries.len(), 1);
    // the stage is drawn on the Background Center row itself
    {
        use ratatui::{Terminal, backend::TestBackend};
        app.serve_cwd = Some("/w".into());
        app.background_manage = true;
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let screen: String = (0..30)
            .map(|y| {
                (0..100)
                    .map(|x| term.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            screen.replace(' ', "").contains("第2步bashcargotest"),
            "stage missing from panel screen:\n{screen}"
        );
        if let Ok(dir) = std::env::var("TANGO_TUI_SHOT_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(
                std::path::Path::new(&dir).join("background-task-progress.txt"),
                &screen,
            );
        }
    }
    // a public text stage replaces the latest step with its first line
    app.frame(
            json!({"type":"task_progress","callId":"c1","taskId":"t1","agent":"general","step":2,
                "tool":"text","detail":"","kind":"text","model":"m","log":"Tests are green now\nnext: commit",
                "background":true,"sessionId":"sess-9"}),
            &mut serve,
        );
    let it = &app.background_items["worker:p:sess-9"];
    assert_eq!(
        app.background_progress_stage(it),
        Some("Tests are green now")
    );
    // finishing clears the live stage
    let mut finished = bg_item(
        "worker:p:sess-9",
        "sess-9",
        "task",
        "task:general build",
        "/w",
        "done",
    );
    finished["sessionId"] = json!("sess-9");
    app.frame(
            json!({"type": "background", "event": "finished", "pendingReconcile": false, "item": finished}),
            &mut serve,
        );
    assert!(app.background_progress.get("sess-9").is_none());
}

#[test]
fn running_background_items_are_pinned_above_the_input_box() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some("/w".into());
    let mut task = bg_item(
        "worker:p:sess-9",
        "sess-9",
        "task",
        "task:general build",
        "/w",
        "running",
    );
    task["sessionId"] = json!("sess-9");
    let now_iso = tango_core::session::iso_of(std::time::SystemTime::now());
    task["startedAt"] = json!(now_iso);
    app.frame(
        json!({"type":"background","event":"started","item":task,"pendingReconcile":false}),
        &mut serve,
    );
    app.frame(
        json!({"type":"task_progress","callId":"c1","taskId":"t1","agent":"general","step":2,
                "tool":"bash","detail":"cargo test","kind":"step","model":"m","log":"cargo test",
                "background":true,"sessionId":"sess-9"}),
        &mut serve,
    );
    let mut proc = bg_item(
        "process:7:1",
        "p7",
        "process",
        "cargo watch -x test",
        "/w",
        "running",
    );
    proc["startedAt"] = json!(now_iso);
    app.frame(
        json!({"type":"background","event":"started","item":proc,"pendingReconcile":false}),
        &mut serve,
    );
    app.frame(
        json!({"type":"background","event":"started",
                "item":bg_item("task:done", "done", "bg", "finished job", "/w", "done"),
                "pendingReconcile":false}),
        &mut serve,
    );

    let screen: String = input_screen(&mut app, 100, 32).join("\n");
    if let Ok(dir) = std::env::var("TANGO_TUI_SHOT_DIR") {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(
            std::path::Path::new(&dir).join("background-running-strip.txt"),
            &screen,
        );
    }
    let tight = screen.replace(' ', "");
    assert!(tight.contains("后台运行中(2)"), "{screen}");
    assert!(
        tight.contains("task:generalbui") && tight.contains("第2步bashcargotest"),
        "{screen}"
    );
    assert!(tight.contains("cargowatch-xtest"), "{screen}");
    assert!(
        !tight.contains("finishedjob"),
        "only Running items stay pinned:\n{screen}"
    );
    let box_area = app.background_running_area;
    assert!(box_area.height > 0);
    assert!(
        box_area.y + box_area.height <= app.input_area.y,
        "pinned strip must sit above the prompt input: box={box_area:?} input={:?}",
        app.input_area
    );

    // clicking the strip asks for /tasks and opens the full Background Center
    serve.sent.clear();
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        box_area.x + 2,
        box_area.y,
    );
    let req: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(req["cmd"], "background_list", "{req}");

    // while the Center itself is open inside the box, the strip does not duplicate it
    app.background_manage = true;
    let _ = input_screen(&mut app, 100, 32);
    assert_eq!(app.background_running_area, Rect::default());

    // live feel: the 120ms beat redraws while background work runs, and the glyph moves
    app.background_manage = false;
    assert!(app.wants_animation());
    assert!(!app.ascii);
    app.think_frame = 0;
    let f0 = app.background_running_spinner();
    app.think_frame = 2;
    let f1 = app.background_running_spinner();
    assert_ne!(f0, f1, "spinner advances with the animation frame");
    app.animations = false;
    assert_eq!(app.background_running_spinner(), "▶");
    assert!(
        !app.wants_animation(),
        "animations off falls back to the 1s heartbeat"
    );
}

#[test]
fn task_calls_summarize_as_agent_and_description() {
    let s = |v: serde_json::Value| App::call_summary(&v);
    assert_eq!(
        s(
            serde_json::json!({"agent": "explore", "description": "find auth", "prompt": "long brief"})
        ),
        "explore · find auth"
    );
    // agent defaults to explore; background is marked
    assert_eq!(
        s(serde_json::json!({"description": "scan", "prompt": "p", "background": true})),
        "explore · scan · 后台"
    );
    // other tools keep their usual summary
    assert_eq!(s(serde_json::json!({"path": "a.ts"})), "a.ts");
}

#[test]
fn expanding_a_task_log_window_grows_it_and_the_button_folds_it_back() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type":"stream","event":{"type":"tool_call_start","id":"c1","name":"task"}}),
        &mut serve,
    );
    for i in 1..=20 {
        app.frame(
                json!({"type":"task_progress","callId":"c1","taskId":"t1","agent":"explore","step":i,"tool":"bash","kind":"step","detail":"x","model":"m","log":format!("step-{i:02}")}),
                &mut serve,
            );
    }
    let screen = input_screen(&mut app, 100, 30);
    click_task_row(&mut app, &mut serve, &screen, "task explore");
    let screen = input_screen(&mut app, 100, 30);
    let strip = screen.iter().filter(|l| l.contains("step-")).count();
    assert_eq!(
        strip, TASK_LOG_LINES,
        "the window opens as the default strip"
    );
    assert!(
        screen.iter().any(|l| l.contains('⤢')),
        "the button invites a click: {screen:#?}"
    );
    // the button grows it; the scroll position (the tail) is kept
    click_task_expand(&mut app, &mut serve, &screen);
    let screen = input_screen(&mut app, 100, 30);
    let grown = screen.iter().filter(|l| l.contains("step-")).count();
    assert!(grown > strip, "grown: {grown} > {strip}");
    assert!(
        screen.iter().any(|l| l.contains('⤡')),
        "the button now folds: {screen:#?}"
    );
    assert_eq!(app.task_logs["t1"].scroll_up, 0, "still following the tail");
    // folding puts the strip back, expanded state and all
    click_task_expand(&mut app, &mut serve, &screen);
    let screen = input_screen(&mut app, 100, 30);
    assert_eq!(
        screen.iter().filter(|l| l.contains("step-")).count(),
        strip,
        "back to the strip"
    );
    assert!(
        screen.iter().any(|l| l.contains('⤢')),
        "the button invites again: {screen:#?}"
    );
}

#[test]
fn clicking_a_task_row_toggles_its_inline_log() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type":"stream","event":{"type":"tool_call_start","id":"c9","name":"task"}}),
        &mut serve,
    );
    app.frame(
            json!({"type":"task_progress","callId":"c9","taskId":"t1","agent":"explore","step":0,"tool":"start","kind":"start","detail":"","model":"m1"}),
            &mut serve,
        );
    app.frame(
            json!({"type":"task_progress","callId":"c9","taskId":"t1","agent":"explore","step":1,"tool":"bash","kind":"step","detail":"ls","model":"m1","log":"ls -la /tmp/sub-dir"}),
            &mut serve,
        );
    app.frame(
            json!({"type":"task_progress","callId":"c9","taskId":"t1","agent":"explore","step":1,"tool":"bash","kind":"output","detail":"","model":"m1","log":"total 0\ndrwxr-xr-x 2"}),
            &mut serve,
        );
    app.frame(
            json!({"type":"task_progress","callId":"c9","taskId":"t1","agent":"explore","step":1,"tool":"text","kind":"text","detail":"","model":"m1","log":"public summary text"}),
            &mut serve,
        );
    // the log is kept from the first frame on, whether or not the panel is open
    assert_eq!(app.task_logs.get("t1").map(|l| l.entries.len()), Some(4));
    let screen = input_screen(&mut app, 100, 30);
    assert!(
        screen.iter().any(|l| l.contains("task explore")),
        "live line: {screen:#?}"
    );
    assert!(
        screen.iter().all(|l| !l.contains("ls -la /tmp/sub-dir")),
        "hidden while closed"
    );
    click_task_row(&mut app, &mut serve, &screen, "task explore");
    let screen = input_screen(&mut app, 100, 30);
    // the default window is the three-row strip: the newest activity is in it, the
    // older step has scrolled out of the strip (the wheel or ⤢ reaches it)
    assert!(
        screen.iter().any(|l| l.contains("total 0")),
        "output: {screen:#?}"
    );
    assert!(
        screen.iter().any(|l| l.contains("public summary text")),
        "text: {screen:#?}"
    );
    assert!(
        screen.iter().all(|l| !l.contains("ls -la /tmp/sub-dir")),
        "strip shows the tail only: {screen:#?}"
    );
    assert!(
        screen.iter().any(|l| l.contains('╭')),
        "framed panel: {screen:#?}"
    );
    assert!(
        screen.iter().any(|l| l.contains('⤢')),
        "expand button in the top-right corner: {screen:#?}"
    );
    // the button grows the window: the whole log is in it now
    click_task_expand(&mut app, &mut serve, &screen);
    let screen = input_screen(&mut app, 100, 30);
    assert!(
        screen.iter().any(|l| l.contains("ls -la /tmp/sub-dir")),
        "grown window: {screen:#?}"
    );
    assert!(
        screen.iter().any(|l| l.contains('⤡')),
        "the button folds back: {screen:#?}"
    );
    // clicking the row again folds the window away; the log stays for the next open
    click_task_row(&mut app, &mut serve, &screen, "task explore");
    let screen = input_screen(&mut app, 100, 30);
    assert!(
        screen.iter().all(|l| !l.contains("ls -la /tmp/sub-dir")),
        "closed: {screen:#?}"
    );
    assert!(
        app.task_logs
            .get("t1")
            .is_some_and(|l| l.entries.len() == 4)
    );
}

#[test]
fn task_log_scroll_pauses_on_scroll_up_and_resumes_at_the_tail() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type":"stream","event":{"type":"tool_call_start","id":"c1","name":"task"}}),
        &mut serve,
    );
    app.frame(
            json!({"type":"task_progress","callId":"c1","taskId":"t1","agent":"explore","step":1,"tool":"bash","kind":"step","detail":"x","model":"m","log":"step-01"}),
            &mut serve,
        );
    for i in 2..=25 {
        app.frame(
                json!({"type":"task_progress","callId":"c1","taskId":"t1","agent":"explore","step":i,"tool":"bash","kind":"step","detail":"x","model":"m","log":format!("step-{i:02}")}),
                &mut serve,
            );
    }
    let screen = input_screen(&mut app, 100, 30);
    click_task_row(&mut app, &mut serve, &screen, "task explore");
    let screen = input_screen(&mut app, 100, 30);
    assert!(
        screen.iter().any(|l| l.contains("step-25")),
        "follows the newest: {screen:#?}"
    );
    assert!(
        screen.iter().all(|l| !l.contains("step-01")),
        "the strip hides the oldest"
    );
    assert_eq!(app.task_logs["t1"].scroll_up, 0);
    // the wheel over the panel scrolls its own lines, not the chat
    let (_, rect) = app.task_log_areas.first().cloned().expect("panel drawn");
    let (px, py) = (rect.x + 6, rect.y + 2);
    mouse(&mut app, &mut serve, MouseEventKind::ScrollUp, px, py);
    let screen = input_screen(&mut app, 100, 30);
    assert!(
        screen.iter().all(|l| !l.contains("step-25")),
        "tail left: {screen:#?}"
    );
    assert!(app.task_logs["t1"].scroll_up > 0, "following paused");
    // new activity while paused leaves the view where it is
    app.frame(
            json!({"type":"task_progress","callId":"c1","taskId":"t1","agent":"explore","step":26,"tool":"bash","kind":"step","detail":"x","model":"m","log":"step-26"}),
            &mut serve,
        );
    let screen = input_screen(&mut app, 100, 30);
    assert!(
        screen.iter().all(|l| !l.contains("step-26")),
        "paused view holds: {screen:#?}"
    );
    // scrolling back down to the bottom resumes following the tail
    let (_, rect) = app.task_log_areas.first().cloned().expect("panel drawn");
    for _ in 0..12 {
        mouse(
            &mut app,
            &mut serve,
            MouseEventKind::ScrollDown,
            rect.x + 6,
            rect.y + 2,
        );
    }
    let screen = input_screen(&mut app, 100, 30);
    assert_eq!(app.task_logs["t1"].scroll_up, 0, "back at the tail");
    assert!(
        screen.iter().any(|l| l.contains("step-26")),
        "tail resumed: {screen:#?}"
    );
}

#[test]
fn concurrent_task_logs_open_under_their_own_rows() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    for id in ["c1", "c2"] {
        app.frame(
            json!({"type":"stream","event":{"type":"tool_call_start","id":id,"name":"task"}}),
            &mut serve,
        );
    }
    app.frame(
            json!({"type":"task_progress","callId":"c1","taskId":"t1","agent":"explore","step":1,"tool":"bash","kind":"step","detail":"a","model":"m","log":"explore-only-line"}),
            &mut serve,
        );
    app.frame(
            json!({"type":"task_progress","callId":"c2","taskId":"t2","agent":"general","step":1,"tool":"read","kind":"step","detail":"b","model":"m","log":"general-only-line"}),
            &mut serve,
        );
    let screen = input_screen(&mut app, 100, 30);
    click_task_row(&mut app, &mut serve, &screen, "task explore");
    let screen = input_screen(&mut app, 100, 30);
    assert!(
        screen.iter().any(|l| l.contains("explore-only-line")),
        "first open: {screen:#?}"
    );
    assert!(
        screen.iter().all(|l| !l.contains("general-only-line")),
        "second stays closed"
    );
    click_task_row(&mut app, &mut serve, &screen, "task general");
    let screen = input_screen(&mut app, 100, 30);
    assert!(
        screen.iter().any(|l| l.contains("explore-only-line")),
        "first stays open"
    );
    assert!(
        screen.iter().any(|l| l.contains("general-only-line")),
        "second open too: {screen:#?}"
    );
    // closing one leaves the other open
    click_task_row(&mut app, &mut serve, &screen, "task explore");
    let screen = input_screen(&mut app, 100, 30);
    assert!(
        screen.iter().all(|l| !l.contains("explore-only-line")),
        "first closed"
    );
    assert!(
        screen.iter().any(|l| l.contains("general-only-line")),
        "second untouched"
    );
}

#[test]
fn task_log_panel_fits_multiline_output_on_a_short_terminal() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type":"stream","event":{"type":"tool_call_start","id":"c1","name":"task"}}),
        &mut serve,
    );
    let output: String = (1..=30)
        .map(|i| format!("out-line-{i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.frame(
            json!({"type":"task_progress","callId":"c1","taskId":"t1","agent":"explore","step":1,"tool":"bash","kind":"step","detail":"x","model":"m","log":"a very long command line that wraps across the narrow chat window when drawn"}),
            &mut serve,
        );
    app.frame(
            json!({"type":"task_progress","callId":"c1","taskId":"t1","agent":"explore","step":1,"tool":"bash","kind":"output","detail":"","model":"m","log":output}),
            &mut serve,
        );
    // a short terminal must still draw without panicking
    let screen = input_screen(&mut app, 40, 12);
    let y = screen
        .iter()
        .position(|l| l.contains("explore"))
        .or_else(|| screen.iter().position(|l| l.contains("task")))
        .unwrap_or(0) as u16;
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        4,
        y,
    );
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Up(MouseButton::Left),
        4,
        y,
    );
    let screen = input_screen(&mut app, 40, 12);
    assert!(
        screen.iter().any(|l| l.contains("out-line-")),
        "output visible: {screen:#?}"
    );
    assert!(
        screen.iter().any(|l| l.contains("out-line-30")),
        "tail: {screen:#?}"
    );
    let screen = input_screen(&mut app, 80, 30);
    // the default strip shows three content rows
    assert_eq!(screen.iter().filter(|l| l.contains("out-line-")).count(), 3);
    // the expand button grows it: half the terminal's rows, capped
    click_task_expand(&mut app, &mut serve, &screen);
    let screen = input_screen(&mut app, 80, 30);
    let shown = screen.iter().filter(|l| l.contains("out-line-")).count();
    assert!(
        shown > 3 && shown <= 12,
        "grown past the strip, capped at half the screen: {shown} {screen:#?}"
    );
    let rect = app.task_log_areas[0].1;
    for _ in 0..12 {
        mouse(
            &mut app,
            &mut serve,
            MouseEventKind::ScrollUp,
            rect.x + 1,
            rect.y + 1,
        );
    }
    assert!(
        input_screen(&mut app, 80, 30)
            .iter()
            .any(|l| l.contains("out-line-01"))
    );
}

#[test]
fn task_log_history_is_complete_and_session_local() {
    let mut app = App::new();
    for step in 0..501 {
        app.push_task_log(
            "t1",
            "general".into(),
            TaskLogEntry {
                kind: TaskLogKind::Output,
                step,
                tool: "bash".into(),
                text: step.to_string(),
            },
        );
    }
    assert_eq!(app.task_logs["t1"].entries.len(), 501);
    app.toggle_task_log("t1");
    app.respawn_into(None);
    assert!(app.task_logs.is_empty() && app.task_log_open.is_empty());
}

#[test]
fn concurrent_runs_of_the_same_agent_bind_to_their_own_task_rows() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    for id in ["c1", "c2"] {
        app.frame(
            json!({"type":"stream","event":{"type":"tool_call_start","id":id,"name":"task"}}),
            &mut serve,
        );
    }
    // two concurrent `explore` runs: the second starts before the first finishes
    app.frame(
            json!({"type":"task_progress","callId":"c1","taskId":"t1","agent":"explore","step":0,"tool":"start","kind":"start","detail":"","model":"m1"}),
            &mut serve,
        );
    app.frame(
            json!({"type":"task_progress","callId":"c2","taskId":"t2","agent":"explore","step":0,"tool":"start","kind":"start","detail":"","model":"m2"}),
            &mut serve,
        );
    app.frame(
            json!({"type":"task_progress","callId":"c1","taskId":"t1","agent":"explore","step":1,"tool":"grep","kind":"step","detail":"alpha","model":"m1","log":"first-run-command"}),
            &mut serve,
        );
    app.frame(
            json!({"type":"task_progress","callId":"c2","taskId":"t2","agent":"explore","step":1,"tool":"read","kind":"step","detail":"beta","model":"m2","log":"second-run-command"}),
            &mut serve,
        );
    // both live rows exist, each bound to its own task id
    let bound: Vec<Option<&str>> = app
        .lines
        .iter()
        .filter(|l| l.text.starts_with("⚙ task explore"))
        .map(|l| l.task_id.as_deref())
        .collect();
    assert_eq!(bound, vec![Some("t1"), Some("t2")]);
    let screen = input_screen(&mut app, 100, 30);
    assert_eq!(
        screen
            .iter()
            .filter(|l| l.contains("⚙ task explore"))
            .count(),
        2,
        "two live rows: {screen:#?}"
    );
    for (model, needle, other) in [
        ("m1", "first-run-command", "second-run-command"),
        ("m2", "second-run-command", "first-run-command"),
    ] {
        // re-locate the row each time: opening or folding a panel shifts the rows below it
        let screen = input_screen(&mut app, 100, 30);
        let y = screen
            .iter()
            .position(|l| l.contains(&format!("⚙ task explore · {model} ")))
            .expect("live row") as u16;
        mouse(
            &mut app,
            &mut serve,
            MouseEventKind::Down(MouseButton::Left),
            4,
            y,
        );
        mouse(
            &mut app,
            &mut serve,
            MouseEventKind::Up(MouseButton::Left),
            4,
            y,
        );
        let screen = input_screen(&mut app, 100, 30);
        assert!(
            screen.iter().any(|l| l.contains(needle)),
            "own log opens: {screen:#?}"
        );
        assert!(
            screen.iter().all(|l| !l.contains(other)),
            "sibling log stays out: {screen:#?}"
        );
        // bottom-anchoring moves the row up when its panel opens: re-locate before closing
        let y = screen
            .iter()
            .position(|l| l.contains(&format!("⚙ task explore · {model} ")))
            .expect("live row still visible") as u16;
        mouse(
            &mut app,
            &mut serve,
            MouseEventKind::Down(MouseButton::Left),
            4,
            y,
        );
        mouse(
            &mut app,
            &mut serve,
            MouseEventKind::Up(MouseButton::Left),
            4,
            y,
        );
        let screen = input_screen(&mut app, 100, 30);
        assert!(
            screen.iter().all(|l| !l.contains(needle)),
            "closed again: {screen:#?}"
        );
    }
}

#[test]
fn legacy_task_frames_without_call_id_do_not_share_one_row() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    for _ in 0..2 {
        app.frame(
            json!({"type":"stream","event":{"type":"tool_call_start","name":"task"}}),
            &mut serve,
        );
    }
    for (task, log) in [("t1", "legacy-first"), ("t2", "legacy-second")] {
        app.frame(
                json!({"type":"task_progress","taskId":task,"agent":"explore","step":1,"tool":"bash","kind":"step","detail":"x","model":"m","log":log}),
                &mut serve,
            );
    }
    let bound: Vec<Option<&str>> = app
        .lines
        .iter()
        .filter(|l| l.text.starts_with("⚙ task explore"))
        .map(|l| l.task_id.as_deref())
        .collect();
    assert_eq!(bound, vec![Some("t1"), Some("t2")]);
}

#[test]
fn wrapped_task_row_toggles_from_its_second_row_and_scrubs_ansi() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type":"stream","event":{"type":"tool_call_start","id":"c1","name":"task"}}),
        &mut serve,
    );
    app.frame(
            json!({"type":"task_progress","callId":"c1","taskId":"t1","agent":"general","step":3,"tool":"bash","kind":"step","detail":"cargo test --workspace --all-targets -- --nocapture wrapped row click target","model":"deepseek-flash","log":"\u{1b}[32mok\u{1b}[0m\r\n\tcol\u{7}umn"}),
            &mut serve,
        );
    let screen = input_screen(&mut app, 48, 24);
    let first = screen
        .iter()
        .position(|l| l.contains("⚙ task general"))
        .expect("first wrapped row") as u16;
    assert!(
        screen[first as usize + 1].contains("wrapped")
            || screen[first as usize + 1].contains("row")
            || !screen[first as usize + 1].contains("⚙"),
        "the long task line wraps onto a second row: {screen:#?}"
    );
    assert!(
        app.task_logs["t1"]
            .entries
            .iter()
            .all(|e| !e.text.contains('\x1b')
                && !e.text.contains('\r')
                && !e.text.contains('\x07'))
    );
    assert_eq!(app.task_logs["t1"].entries[0].text, "ok\n    column");
    // click the SECOND row of the wrapped ⚙ task line, not its first row
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        6,
        first + 1,
    );
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Up(MouseButton::Left),
        6,
        first + 1,
    );
    let screen = input_screen(&mut app, 48, 24);
    assert!(
        app.task_log_open.iter().any(|k| k == "t1"),
        "clicking a wrapped row opens the panel: {screen:#?}"
    );
    assert!(
        screen.iter().any(|l| l.contains("ok")),
        "clean log drawn: {screen:#?}"
    );
    assert!(
        screen.iter().all(|l| !l.contains('\x1b')),
        "no raw escape reaches the screen"
    );
}

#[test]
fn wheels_scroll_only_the_panel_under_the_pointer() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    for (id, task, agent) in [("c1", "t1", "explore"), ("c2", "t2", "general")] {
        app.frame(
            json!({"type":"stream","event":{"type":"tool_call_start","id":id,"name":"task"}}),
            &mut serve,
        );
        for i in 1..=20 {
            app.frame(
                    json!({"type":"task_progress","callId":id,"taskId":task,"agent":agent,"step":i,"tool":"bash","kind":"step","detail":"x","model":"m","log":format!("{task}-step-{i:02}")}),
                    &mut serve,
                );
        }
    }
    let screen = input_screen(&mut app, 100, 40);
    click_task_row(&mut app, &mut serve, &screen, "task explore");
    let screen = input_screen(&mut app, 100, 40);
    click_task_row(&mut app, &mut serve, &screen, "task general");
    let screen = input_screen(&mut app, 100, 40);
    assert_eq!(
        app.task_log_areas.len(),
        2,
        "both panels visible: {screen:#?}"
    );
    let (first_key, r1) = app.task_log_areas[0].clone();
    let (second_key, _) = app.task_log_areas[1].clone();
    assert_ne!(first_key, second_key);
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::ScrollUp,
        r1.x + 5,
        r1.y + 2,
    );
    let screen = input_screen(&mut app, 100, 40);
    assert!(
        app.task_logs[&first_key].scroll_up > 0,
        "hovered panel scrolled"
    );
    assert_eq!(
        app.task_logs[&second_key].scroll_up, 0,
        "other panel still follows its tail"
    );
    assert!(
        screen.iter().any(|l| l.contains("t2-step-20")),
        "second tail still visible: {screen:#?}"
    );
    // wheel outside any panel scrolls the chat, not either log
    let before = app.task_logs[&first_key].scroll_up;
    mouse(&mut app, &mut serve, MouseEventKind::ScrollUp, 2, 0);
    assert_eq!(
        app.task_logs[&first_key].scroll_up, before,
        "chat wheel leaves logs alone"
    );
}

#[test]
fn retained_chat_lines_use_semantic_tones() {
    let mut app = App::new();
    app.push("old", Tone::Muted);
    app.theme = Theme::light();
    let lines = app.chat_lines();
    assert_eq!(lines[0].tone, Tone::Muted);
    assert_eq!(
        app.theme.style(lines[0].tone),
        Theme::light().style(Tone::Muted)
    );
}

#[test]
fn hello_resolves_theme() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({
            "type": "hello", "sessionId": "12345678", "model": "mock/mock",
            "mode": "ask", "theme": "light", "tools": []
        }),
        &mut serve,
    );
    assert!(app.theme.light);
}

#[test]
fn long_user_prompt_is_collapsed_but_full_text_is_retained() {
    let mut app = App::new();
    let text = (1..=30)
        .map(|n| format!("line-{n}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.push_user(&text);
    assert_eq!(app.lines.len(), 1);
    assert!(app.lines[0].text.contains("粘贴"));
    assert!(app.lines[0].text.contains("line-1"));
    assert!(!app.lines[0].text.contains("line-30"));
    assert_eq!(app.lines[0].output.as_deref(), Some(text.as_str()));
}

#[test]
fn short_user_prompt_stays_inline() {
    let mut app = App::new();
    app.push_user("hello\nworld");
    assert_eq!(app.lines.len(), 1, "one prompt, one bubble");
    assert_eq!(app.lines[0].text, "❯ hello\nworld");
    assert_eq!(app.lines[0].output, None);
}

#[test]
fn user_prompt_newlines_become_real_rows_in_one_bubble() {
    let texts = vec!["❯ hello\nworld\n\nend".to_string()];
    let mut rows = wrap_chat_rows_mixed(&texts, 40, &[true], &[], &[], true);
    layout_user_bubbles(&mut rows, &[true], 40, true);
    let body: Vec<&str> = rows
        .iter()
        .filter(|r| !r.border)
        .map(|r| r.text.as_str())
        .collect();
    assert_eq!(body, vec!["❯ hello", "world", "", "end"]);
    assert_eq!(
        rows.iter().filter(|r| r.border).count(),
        2,
        "a single frame"
    );
    // char offsets still index the whole text, skipping each '\n'
    let spans: Vec<(usize, usize)> = rows
        .iter()
        .filter(|r| !r.border)
        .map(|r| (r.cs, r.ce))
        .collect();
    assert_eq!(spans, vec![(0, 7), (8, 13), (14, 14), (15, 18)]);
}

#[test]
fn prompt_marker_stays_on_the_first_row_of_a_long_cjk_run() {
    let texts = vec!["❯ 这是一个很长很长的中文句子没有空格一直写下去".to_string()];
    let rows = wrap_chat_rows(&texts, 20);
    assert!(rows[0].text.starts_with("❯ 这是"), "{:?}", rows[0].text);
    assert!(rows.iter().all(|r| display_width(&r.text) <= 20));
    // short words still wrap at spaces
    let rows = wrap_chat_rows(&["❯ hello wonderful world".to_string()], 12);
    let got: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(got, vec!["❯ hello ", "wonderful ", "world"]);
}

#[test]
fn a_chinese_sentence_fills_its_row_instead_of_moving_whole_to_the_next() {
    // the group help's own paragraph: after "`fast`、`smart` " comes a long stretch of
    // Chinese. Taken for one word it moved whole to the next row and left a third of
    // the line blank.
    let text = "模型组是 config.json 的 `groups` 里的一张有序名单：平时用第一个，它失败（余额不足、密钥失效、超时、反复重读同一个文件）时自动换下一个，这一轮不中断。`fast`、`smart` 只是两个常用的名字，不是内置的——不写进配置就没有任何作用。";
    let w = 96;
    let rows = wrap_chat_rows(&[text.to_string()], w);
    assert!(
        rows.iter().all(|r| display_width(&r.text) <= w),
        "{:?}",
        rows
    );
    // every row but the last is nearly full
    for r in &rows[..rows.len() - 1] {
        let cols = display_width(&r.text);
        assert!(cols >= w - 8, "{cols} cols: {:?}", r.text);
    }
    // nothing lost, and the id inside the Chinese is in one piece
    let joined: String = rows.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(joined, text);
    assert!(
        rows.iter().any(|r| r.text.contains("config.json")),
        "{:?}",
        rows
    );

    // a short Chinese word after a space is still a word: it is never cut in two
    let text = "一二三四五六七八九十 使用 config.json 就好，别的都不用改。";
    for w in 12..=48 {
        let rows = wrap_chat_rows(&[text.to_string()], w);
        assert!(
            rows.iter().all(|r| display_width(&r.text) <= w),
            "w={w}: {:?}",
            rows
        );
        let joined: String = rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(joined, text, "w={w}");
        // the only way "使用" is cut is a row that ends on 使
        assert!(
            rows.iter().all(|r| !r.text.ends_with('使')),
            "w={w}: 使用 was split: {:?}",
            rows
        );
    }
}
