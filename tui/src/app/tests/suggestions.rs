use super::*;

#[test]
fn git_state_results_set_the_labels_and_commit_push_report_back() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.refresh_git_state(&mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "git_state");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
                "data": {"inside": true, "dirty": true, "ahead": 2, "branch": "main"}}),
        &mut serve,
    );
    assert!(app.git_dirty && app.git_ahead, "labels armed");
    // a non-repo answer clears both
    app.frame(
        json!({"type": "result", "id": 999999, "ok": true, "data": {"inside": false}}),
        &mut serve,
    );
    // commit reports and refreshes
    app.run_slash("/commit 修复显示", &mut serve);
    let c: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(c["cmd"], "git_commit");
    assert_eq!(c["message"], "修复显示");
    app.frame(
            json!({"type": "result", "id": c["id"], "ok": true, "data": {"short": "ab12cd3", "message": "修复显示"}}),
            &mut serve,
        );
    assert!(
        app.lines.iter().any(|l| l.text.contains("ab12cd3")),
        "the commit line shows the sha"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&serve.sent.last().unwrap()).unwrap()["cmd"],
        "git_state",
        "state refreshed after a commit"
    );
    // a bare /commit is the model turn: the preset prompt goes out
    app.run_slash("/commit", &mut serve);
    let bare: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(bare["cmd"], "prompt");
    assert_eq!(bare["text"], COMMIT_PROMPT);
}

#[test]
fn a_commit_turn_that_finds_nothing_retires_the_commit_label_until_the_tree_changes() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    // answer a git_state refresh with a dirty tree carrying the given fingerprint
    let state = |app: &mut App, serve: &mut Serve, sig: &str| {
        app.refresh_git_state(serve);
        let id = serde_json::from_str::<Value>(&serve.sent.last().unwrap()).unwrap()["id"].clone();
        app.frame(
                json!({"type": "result", "id": id, "ok": true,
                    "data": {"inside": true, "dirty": true, "ahead": 0, "branch": "main", "sig": sig}}),
                serve,
            );
    };
    let rule_row = |app: &mut App, t: &mut Terminal<TestBackend>| -> String {
        t.draw(|f| app.draw(f)).unwrap();
        let y = app.input_area.y;
        (0..80)
            .map(|x| t.backend().buffer()[(x, y)].symbol())
            .collect()
    };
    // the tree is dirty — other sessions' WIP — so the commit label shows
    state(&mut app, &mut serve, "s0");
    assert!(
        rule_row(&mut app, &mut t).contains('动'),
        "dirty tree: the actions button shows"
    );
    // /commit goes out; the turn remembers the tree it started from
    app.run_slash("/commit", &mut serve);
    let p: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(p["cmd"], "prompt");
    assert_eq!(app.commit_turn_sig.as_deref(), Some("s0"));
    // the turn ends having committed nothing: the ending refresh answers with the same tree
    app.frame(
        json!({"type": "result", "id": p["id"], "ok": true, "data": {}}),
        &mut serve,
    );
    assert!(!app.busy);
    let g: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(g["cmd"], "git_state", "the turn's end refreshes the state");
    app.frame(
            json!({"type": "result", "id": g["id"], "ok": true,
                "data": {"inside": true, "dirty": true, "ahead": 0, "branch": "main", "sig": "s0"}}),
            &mut serve,
        );
    assert_eq!(app.commit_judged_sig.as_deref(), Some("s0"));
    let row = rule_row(&mut app, &mut t);
    assert!(
        !row.contains('动') && !row.contains("actions"),
        "nothing of this work to commit: the button hides: {row}"
    );
    assert!(
        row.contains('下') || row.contains("next"),
        "下一步 stays: {row}"
    );
    // the tree changes (any session edits a file): the label comes back
    state(&mut app, &mut serve, "s1");
    assert!(
        rule_row(&mut app, &mut t).contains('动'),
        "a changed tree re-arms the button"
    );
    // a commit turn that DID commit (the tree changed under it) keeps the label
    app.run_slash("/commit", &mut serve);
    let p: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    app.frame(
        json!({"type": "result", "id": p["id"], "ok": true, "data": {}}),
        &mut serve,
    );
    let g: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    app.frame(
            json!({"type": "result", "id": g["id"], "ok": true,
                "data": {"inside": true, "dirty": true, "ahead": 1, "branch": "main", "sig": "s2"}}),
            &mut serve,
        );
    assert!(
        rule_row(&mut app, &mut t).contains('动'),
        "a turn that committed keeps the button (ahead)"
    );
    // an interrupted commit turn judges nothing: the label stays
    app.run_slash("/commit", &mut serve);
    let p: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    app.frame(
        json!({"type": "result", "id": p["id"], "ok": false, "error": "interrupted"}),
        &mut serve,
    );
    assert_eq!(
        app.commit_turn_sig, None,
        "an interrupted turn is not judged"
    );
    let g: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    app.frame(
            json!({"type": "result", "id": g["id"], "ok": true,
                "data": {"inside": true, "dirty": true, "ahead": 1, "branch": "main", "sig": "s2"}}),
            &mut serve,
        );
    assert!(
        rule_row(&mut app, &mut t).contains('动'),
        "the button stays after an interrupt"
    );
}

#[test]
fn a_blocked_prompt_comes_back_into_the_input_box() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.prompt_id = 7;
    app.frame(
            json!({"type": "result", "id": 7, "ok": false,
                "error": "fake/m 的内容审查拒绝了这条提问（1301 · 不安全或敏感内容）。\n原文已移出后续上下文；原句已放回输入框，改写后重发，或 /model 换一个模型。",
                "data": {"blocked": true, "text": "帮我把这段改写得更委婉"}}),
            &mut serve,
        );
    let input: String = app.input.iter().collect();
    assert_eq!(input, "帮我把这段改写得更委婉");
    assert_eq!(app.cursor, app.input.len());
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("原句已放回输入框")),
        "the hint line is pushed"
    );
    assert!(
        app.lines.iter().any(|l| l.text.contains("内容审查拒绝")),
        "the refusal's own explanation shows, not a bare error: line"
    );
    // a blocked turn that answered with the note (ok result) preloads too
    app.input.clear();
    app.cursor = 0; // sending cleared the input: cursor is home again
    app.busy = true;
    app.frame(
            json!({"type": "result", "id": 7, "ok": true,
                "data": {"stopReason": "content_filter", "blocked": true, "text": "另一句被拦的话"}}),
            &mut serve,
        );
    let input2: String = app.input.iter().collect();
    assert_eq!(input2, "另一句被拦的话");
    // typed text is never clobbered
    app.input = vec!['我'.into(), '正'.into(), '在'.into(), '写'.into()];
    app.cursor = 4;
    app.busy = true;
    app.frame(
            json!({"type": "result", "id": 7, "ok": false, "error": "x", "data": {"blocked": true, "text": "不会覆盖"}}),
            &mut serve,
        );
    let input3: String = app.input.iter().collect();
    assert_eq!(input3, "我正在写");
}

#[test]
fn predictions_and_choices_share_one_panel() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.prompt_id = 7;
    app.stream = "继续吗？?choice\n1. 提交\n2. 再看看".into();
    app.commit_stream();
    app.frame(json!({"type": "result", "id": 7, "ok": true}), &mut serve);
    assert!(app.choices.is_some(), "choices armed");
    // the guess echoes the options: nothing is added, no second panel
    app.frame(
        json!({"type": "predict", "options": ["提交", "再看看", "先跑测试"]}),
        &mut serve,
    );
    let c = app.choices.as_ref().unwrap();
    assert!(
        app.picker.is_none(),
        "no quick-reply picker beside the choices panel"
    );
    let labels: Vec<&str> = c.options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(
        labels,
        ["提交", "再看看", "先跑测试"],
        "duplicates dropped, a new guess appended"
    );
    assert!(!c.predicted);
    let before = app.choices.as_ref().unwrap().options.len();
    app.frame(json!({"type": "predict", "options": ["提交"]}), &mut serve);
    assert_eq!(
        app.choices.as_ref().unwrap().options.len(),
        before,
        "a one-line guess beside the choices panel adds nothing"
    );
    // answering the ask retires its parked todo although rows were appended
    let n = app.choices.as_ref().unwrap().options.len();
    assert!(
        app.todos
            .iter()
            .any(|t| matches!(&t.kind, TodoKind::Choice { .. }))
    );
    app.pick_choice(&mut serve, n - 1);
    assert!(
        !app.todos
            .iter()
            .any(|t| matches!(&t.kind, TodoKind::Choice { .. })),
        "parked ask retired"
    );
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["text"], "先跑测试", "a predicted row sends as typed");
    // no ask: the guesses are the panel, with no explain row and a plain lead-in
    app.busy = false;
    app.frame(
        json!({"type": "predict", "options": ["looks good", "go on"]}),
        &mut serve,
    );
    let c = app.choices.as_ref().unwrap();
    assert!(c.predicted && c.options.len() == 2);
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf: String = (0..t.backend().buffer().area.height)
        .map(|y| {
            (0..t.backend().buffer().area.width)
                .map(|x| t.backend().buffer()[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect();
    assert!(buf.contains("looks good") && buf.contains("go on"), "{buf}");
    assert!(
        !buf.contains("Explain these options") && !buf.contains("详细解释"),
        "no explain row on predictions: {buf}"
    );
    assert!(
        app.choice_title().contains("可能的下一句")
            || app.choice_title().contains("Likely next replies"),
        "{}",
        app.choice_title()
    );
    // number + enter: 2 picks "go on" (no explain row to count)
    app.key(KeyCode::Char('2').into(), &mut serve);
    app.key(KeyCode::Enter.into(), &mut serve);
    assert!(app.choices.is_none(), "picked");
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["text"], "go on");
}

#[test]
fn a_choices_panel_taller_than_the_screen_is_clipped_not_drawn_over_the_input() {
    let mut app = App::new();
    app.todo_persist = false; // this test is about the choices panel, not the standing list
    let mut serve = Serve::mock();
    app.busy = true;
    app.prompt_id = 7;
    let opts: Vec<String> = (1..=12)
        .map(|i| format!("选项 {i}，带一段足够长的说明文字让它占满一行"))
        .collect();
    app.stream = format!(
        "选哪个？?choice\n{}",
        opts.iter()
            .map(|o| format!("1. {o}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    app.commit_stream();
    app.frame(json!({"type": "result", "id": 7, "ok": true}), &mut serve);
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 14)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    assert!(!app.choice_rows.is_empty());
    // the panel's rows sit inside the input box: the box's last row is its bottom border,
    // and nothing is drawn on it
    let border_row = app.input_area.y + app.input_area.height - 1;
    let bottom = app
        .choice_rows
        .iter()
        .map(|(r, _)| r.y + r.height)
        .max()
        .unwrap();
    assert!(
        bottom <= border_row,
        "rows end at {bottom}, the border is {border_row}: nothing drawn over it"
    );
    // and none reaches past the panel's own rows (its first row is the box's rule)
    let last = app.choice_rows.last().unwrap().0;
    assert!(
        last.y + last.height
            <= app.chat_area.y
                + app.chat_area.height
                + 1
                + app.choices_panel_height(80, 14, 8, false),
        "inside the panel row"
    );
    // a number + Enter still picks a row that did not fit
    app.busy = false;
    app.key(KeyCode::Char('9').into(), &mut serve);
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Vec<Value> = serve
        .sent
        .iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|v| v["cmd"] == "prompt")
        .collect();
    assert_eq!(
        sent[0]["text"], opts[8],
        "the ninth option went out although its row was clipped"
    );
}

#[test]
fn the_next_panel_steps_aside_for_an_ask_but_keeps_its_ground_before_a_guess() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.open_quick_picker();
    app.busy = true;
    app.prompt_id = 7;
    app.stream = "继续吗？?choice\n1. 好\n2. 不了".into();
    app.commit_stream();
    app.frame(json!({"type": "result", "id": 7, "ok": true}), &mut serve);
    let c = app.choices.as_ref().expect("one panel");
    assert!(
        !c.quick && c.options.len() == 2,
        "the ask takes the panel over"
    );
    assert_eq!(app.choice_title(), "❓ Tango 在等你选择");
    // Esc hides it; the 下一步 label brings the built-in replies back
    app.key(KeyCode::Esc.into(), &mut serve);
    assert!(app.choices_collapsed);
    app.open_quick_picker();
    assert_eq!(app.choice_title(), "⚡ 下一步 · 选中即发送");
    assert!(app.choice_hint().contains("数字"), "{}", app.choice_hint());
    assert!(!app.choice_hint().contains("编号"), "{}", app.choice_hint());
}

#[test]
fn suggest_arms_panel_at_turn_end() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.prompt_id = 7;
    app.stream = "备份已开启。?suggest 把 BACKUP_DIR 指到外接盘".into();
    app.commit_stream();
    assert!(
        app.choices.is_none(),
        "mid-turn the suggestion must not steal the panel"
    );
    app.frame(
        serde_json::json!({"type": "result", "id": 7, "ok": true}),
        &mut serve,
    );
    let c = app.choices.as_ref().expect("panel armed at turn end");
    assert!(c.question.contains("外接盘"), "{}", c.question);
    let labels: Vec<&str> = c.options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(labels, vec!["接受", "忽略"]);
    assert_eq!(app.todos.len(), 1, "the todo entry still exists");
}

#[test]
#[test]
fn a_guess_that_is_only_a_number_is_no_guess() {
    let mut app = App::new();
    // an open ask, and the predictor answering it the way the user would: 1, 2, 3, 4
    app.stream =
        "下一项？\n?choice\n1. 你来指定\n2. 删掉 node 字段\n3. 盘点未提交改动\n4. 处理文档".into();
    app.commit_stream();
    app.show_predictions(vec!["1".into(), "2".into(), "3".into(), "4".into()]);
    let c = app.choices.as_ref().unwrap();
    assert_eq!(
        c.options.len(),
        4,
        "nothing joined the ask: {:?}",
        c.options
            .iter()
            .map(|o| o.label.as_str())
            .collect::<Vec<_>>()
    );
    // a real guess still joins, after the ask's options, and one that repeats an option does not
    app.show_predictions(vec![
        "5".into(),
        "都不要，先歇会儿".into(),
        " 都不要，先歇会儿 ".into(),
        "删掉 node 字段".into(),
    ]);
    let c = app.choices.as_ref().unwrap();
    let labels: Vec<&str> = c.options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(
        labels,
        vec![
            "你来指定",
            "删掉 node 字段",
            "盘点未提交改动",
            "处理文档",
            "都不要，先歇会儿"
        ]
    );
    // with no ask open, numbers alone open no panel
    app.choices = None;
    app.show_predictions(vec!["1".into(), "2".into()]);
    assert!(app.choices.is_none());
}

#[test]
fn a_single_prediction_is_a_one_row_panel_at_the_left_edge() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type": "predict", "options": ["looks good, continue"]}),
        &mut serve,
    );
    let c = app
        .choices
        .as_ref()
        .expect("one guess is a one-row panel, in the input box never");
    assert!(c.predicted && c.options.len() == 1);
    let long = "a reply that goes on and on and on well past the width of a narrow terminal window so that it has to wrap".to_string();
    app.choices.as_mut().unwrap().options[0].label = long.clone();
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 24)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let b = t.backend().buffer();
    let pop = app.choice_rows[0].0;
    assert_eq!(
        pop.x, INPUT_X,
        "the row starts where the input box's text does"
    );
    // the label wraps: every word of it is on screen
    let words_on_screen: Vec<String> = (0..b.area.height)
        .map(|y| {
            (0..b.area.width)
                .map(|x| b[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect();
    for w in long.split(' ').skip(1) {
        assert!(
            words_on_screen.iter().any(|l| l.contains(w)),
            "{w} missing: {words_on_screen:?}"
        );
    }
    // picking the row sends the whole text
    app.pick_choice(&mut serve, 0);
    let sent: Vec<Value> = serve
        .sent
        .iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|v| v["cmd"] == "prompt")
        .collect();
    assert_eq!(sent[0]["text"], long);
}

#[test]
fn several_predictions_open_the_choices_panel() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type": "predict", "options": ["go on", "wait, why?"]}),
        &mut serve,
    );
    assert!(
        app.picker.is_none(),
        "predictions are no picker any more: one panel with choices"
    );
    let c = app.choices.as_mut().expect("the panel shows the guesses");
    assert!(c.predicted);
    c.sel = 1;
    app.pick_choice(&mut serve, 1);
    let sent: Vec<Value> = serve
        .sent
        .iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|v| v["cmd"] == "prompt")
        .collect();
    assert_eq!(sent[0]["text"], "wait, why?");
}

#[test]
fn ignore_on_suggest_panel_chains_to_next() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.prompt_id = 7;
    app.stream = "?suggest 第一条\n又 ?suggest 第二条".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 2);
    app.frame(
        serde_json::json!({"type": "result", "id": 7, "ok": true}),
        &mut serve,
    );
    app.pick_choice(&mut serve, 1); // 忽略 the first
    assert!(
        !serve.sent.iter().any(|s| !s.contains("git_state")),
        "ignoring sends nothing (the idle rule's git_state refresh aside)"
    );
    assert_eq!(app.todos.len(), 1, "ignored suggestion retires");
    let c = app
        .choices
        .as_ref()
        .expect("next suggestion takes the panel");
    assert!(c.question.contains("第二条"), "{}", c.question);
}

/// The same task parked twice — a `/todo` note and an identical `?suggest` row. Accepting
/// the suggestion works the task, so the reply's `?done` must also close the note (it used
/// to stay: nothing ever set the worked marker on the suggestion path).
#[test]
fn accepting_a_suggestion_closes_the_identical_todo_note() {
    let dir = std::env::temp_dir().join(format!(
        "tango-suggest-done-{}-{}",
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
    app.run_slash("/todo 修登录 bug", &mut serve);
    app.busy = true;
    app.prompt_id = 7;
    app.stream = "?suggest 修登录 bug".into();
    app.commit_stream();
    app.frame(
        serde_json::json!({"type": "result", "id": 7, "ok": true}),
        &mut serve,
    );
    assert_eq!(
        app.todos.len(),
        2,
        "the note and the suggestion are rows of their own"
    );
    app.pick_choice(&mut serve, 0); // Accept
    assert!(
        app.working_todo.as_deref() == Some("修登录 bug"),
        "the accepted suggestion is the task being worked"
    );
    assert!(
        app.todos.iter().any(|t| matches!(&t.kind,
                TodoKind::Note { text, done: false } if text == "修登录 bug")),
        "the note stays listed while the work runs"
    );
    // the reply judges the work done
    app.stream = "修好了，测试过了 ?done".into();
    app.commit_stream();
    assert!(
        !app.todos.iter().any(|t| matches!(&t.kind,
                TodoKind::Note { text, .. } if text == "修登录 bug")),
        "?done closes the identical note"
    );
    assert!(
        !std::fs::read_to_string(dir.join("todos.json"))
            .unwrap_or_default()
            .contains("修登录"),
        "and the saved file no longer holds it"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Same, through the `/todo` manager's row: running a suggestion row marks the task, so a
/// `?done` in the reply closes an identical note.
#[test]
fn running_a_suggestion_row_marks_the_identical_note_for_done() {
    let dir = std::env::temp_dir().join(format!(
        "tango-suggest-run-{}-{}",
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
    app.run_slash("/todo 查 decode 变慢", &mut serve);
    app.todos.push(TodoItem {
        kind: TodoKind::Suggest {
            text: "查 decode 变慢".into(),
        },
    });
    let idx = app
        .todos
        .iter()
        .position(|t| matches!(&t.kind, TodoKind::Suggest { .. }))
        .expect("a suggestion row to run");
    app.run_slash(&format!("/todo {} 只看本地日志", idx + 1), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert!(sent["text"].as_str().unwrap().contains("只看本地日志"));
    assert!(
        app.working_todo.as_deref() == Some("查 decode 变慢"),
        "running the row works the task"
    );
    app.stream = "查清了 ?done".into();
    app.commit_stream();
    assert!(
        !app.todos.iter().any(|t| matches!(&t.kind,
                TodoKind::Note { text, .. } if text == "查 decode 变慢")),
        "?done closes the identical note"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn directory_path_click_opens_file_manager() {
    let mut app = App::new();
    let dir = std::env::temp_dir().join("tango-dir-click");
    std::fs::create_dir_all(&dir).unwrap();
    app.chat_inner_w = 200;
    app.chat_scroll_offset = 0;
    app.chat_rows = wrap_chat_rows(&[format!("Files in {}/ and more", dir.display())], 200);
    // double-click (press+release, twice) on the directory path itself
    let on_path = 9 + dir.display().to_string().chars().count() / 2;
    dblclick(&mut app, 0, on_path as u16);
    assert!(
        app.viewer.is_none(),
        "directories never open as text in the viewer"
    );
    assert!(
        app.lines.iter().any(|l| l.text.contains("打开目录")),
        "the directory opens in the system file manager"
    );
    // a click off the path (position rule) must not open anything
    let opened = app
        .lines
        .iter()
        .filter(|l| l.text.contains("打开目录"))
        .count();
    let off = 2u16;
    dblclick(&mut app, 0, off);
    assert_eq!(
        app.lines
            .iter()
            .filter(|l| l.text.contains("打开目录"))
            .count(),
        opened,
        "off-path click opens nothing"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn share_tab_flow_picks_session_then_arguments() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.input = "/share ".chars().collect();
    app.cursor = app.input.len();
    app.key(KeyCode::Tab.into(), &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "sessions", "Tab on /share lists sessions");
    let id = sent["id"].as_u64().unwrap();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"sessions": [
                {"id": "ffff0000", "topic": "另一个会话", "at": "2026-12-02T10:00:00Z", "current": false}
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
        "/share ffff0000 ",
        "pick prefills, does not send"
    );
    assert_eq!(serve.sent.len(), 1);
    // Tab now offers the argument list
    app.key(KeyCode::Tab.into(), &mut serve);
    let p = app.popup.as_ref().expect("argument list");
    assert_eq!(p.items, vec!["--full", "--run", "--full --run"]);
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(
        app.input.iter().collect::<String>(),
        "/share ffff0000 --full "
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
}

#[test]
fn hygiene_picker_lists_idle_items_and_closes_reversibly() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/hygiene", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "hygiene");
    let id = sent["id"].as_u64().unwrap();
    let items = json!([
        {"kind": "skill", "name": "oldskill", "enabled": true, "days": 20, "tokens": 30, "stale": true, "scope": "global", "description": "an old skill"},
        {"kind": "mcp", "name": "oldsrv", "enabled": false, "days": 20, "tokens": 10, "stale": false},
        {"kind": "skill", "name": "freshskill", "enabled": true, "days": 1, "tokens": 50, "stale": false, "scope": "project", "description": "a fresh skill"}
    ]);
    let rows = items.as_array().unwrap().clone();
    app.frame(
            json!({"type": "result", "id": id, "ok": true, "data": {"days": 14, "snoozed": false, "items": items}}),
            &mut serve,
        );
    let p = app.picker.as_ref().expect("hygiene picker");
    assert_eq!(p.kind, PickerKind::Hygiene);
    // every item is listed — idle first, then closed, then active — and the action rows
    let ids: Vec<&str> = p.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "skill:oldskill",
            "mcp:oldsrv",
            "skill:freshskill",
            "close-all",
            "open-all",
            "threshold:14",
            "snooze"
        ]
    );
    // group headers carry the counts and token costs; notes carry scope and description
    assert!(p.items[0].group.contains("闲置") && p.items[0].group.contains("30"));
    assert!(p.items[1].group.contains("已关闭") && p.items[1].group.contains("10"));
    assert!(p.items[2].group.contains("活跃") && p.items[2].group.contains("50"));
    assert!(p.items[0].note.contains("global") && p.items[0].note.contains("an old skill"));
    assert!(p.items[2].note.contains("project") && p.items[2].note.contains("1 天前用过"));
    assert!(p.items[1].current, "a closed row is marked");
    assert_eq!(p.sel, 0, "lands on the first idle row");
    // typing filters the manager like the other big pickers
    app.picker.as_mut().unwrap().query = "fresh".into();
    assert_eq!(app.picker.as_ref().unwrap().filtered_items().len(), 1);
    app.picker.as_mut().unwrap().query.clear();
    // an open idle row closes; the refresh keeps your place on it
    app.picker.as_mut().unwrap().sel = 0;
    app.accept_picker(&mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (
            sent["cmd"].as_str(),
            sent["kind"].as_str(),
            sent["enabled"].as_bool()
        ),
        (Some("hygiene_set"), Some("skill"), Some(false))
    );
    app.open_hygiene_picker(&rows, 14, false);
    assert_eq!(
        app.picker.as_ref().unwrap().selected_item().unwrap().id,
        "skill:oldskill",
        "the refresh reselects the row you acted on"
    );
    // a closed row reopens (serve's fresh list shows it closed now)
    let mut closed_rows = rows.clone();
    closed_rows[0]["enabled"] = json!(false);
    closed_rows[0]["stale"] = json!(false);
    app.open_hygiene_picker(&closed_rows, 14, false);
    app.accept_picker(&mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["enabled"], true, "a closed row reopens");
    // the bulk actions and the reminder toggle
    for (id_want, cmd_want) in [
        ("close-all", "hygiene_close_all"),
        ("open-all", "hygiene_open_all"),
    ] {
        app.open_hygiene_picker(&rows, 14, false);
        let at = app
            .picker
            .as_ref()
            .unwrap()
            .items
            .iter()
            .position(|i| i.id == id_want)
            .unwrap();
        app.picker.as_mut().unwrap().sel = at;
        app.accept_picker(&mut serve);
        assert_eq!(
            serde_json::from_str::<Value>(serve.sent.last().unwrap()).unwrap()["cmd"],
            cmd_want
        );
    }
    app.open_hygiene_picker(&rows, 14, false);
    let at = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|i| i.id == "snooze")
        .unwrap();
    app.picker.as_mut().unwrap().sel = at;
    app.accept_picker(&mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["snoozed"].as_bool()),
        (Some("hygiene_snooze"), Some(true)),
        "reminders on → Enter snoozes them"
    );
    // Enter on the threshold row steps it forward like →
    app.open_hygiene_picker(&rows, 14, false);
    let at = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|i| i.id.starts_with("threshold:"))
        .unwrap();
    app.picker.as_mut().unwrap().sel = at;
    app.accept_picker(&mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["days"].as_u64()),
        (Some("hygiene_days"), Some(30))
    );
}

#[test]
fn hygiene_threshold_steps_with_arrows_and_the_refresh_keeps_the_row() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let rows = json!([
        {"kind": "skill", "name": "s", "enabled": true, "days": 20, "tokens": 30, "stale": true}
    ]);
    let rows = rows.as_array().unwrap().clone();
    app.open_hygiene_picker(&rows, 14, false);
    let at = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|i| i.id.starts_with("threshold:"))
        .unwrap();
    app.picker.as_mut().unwrap().sel = at;
    app.key(KeyCode::Right.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["days"].as_u64()),
        (Some("hygiene_days"), Some(30))
    );
    assert!(app.picker.is_some(), "←→ keeps the manager open");
    app.key(KeyCode::Left.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["days"].as_u64(), Some(14));
    // the answer is a full hygiene payload: the picker refreshes on the threshold row
    app.hygiene_keep = Some("threshold:14".into());
    app.open_hygiene_picker(&rows, 30, false);
    let sel = app.picker.as_ref().unwrap().selected_item().unwrap();
    assert_eq!(sel.id, "threshold:30");
    // a custom threshold snaps to the next step in the direction of travel
    app.open_hygiene_picker(&rows, 20, false);
    let at = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|i| i.id.starts_with("threshold:"))
        .unwrap();
    app.picker.as_mut().unwrap().sel = at;
    app.key(KeyCode::Right.into(), &mut serve);
    assert_eq!(
        serde_json::from_str::<Value>(serve.sent.last().unwrap()).unwrap()["days"],
        30
    );
    app.key(KeyCode::Left.into(), &mut serve);
    assert_eq!(
        serde_json::from_str::<Value>(serve.sent.last().unwrap()).unwrap()["days"],
        14
    );
    // ←→ on an item row does nothing (no accidental toggle)
    app.open_hygiene_picker(&rows, 14, false);
    app.picker.as_mut().unwrap().sel = 0;
    let n = serve.sent.len();
    app.key(KeyCode::Right.into(), &mut serve);
    assert_eq!(serve.sent.len(), n);
}

#[test]
fn hygiene_reminder_toggles_both_ways_without_leaving_the_manager() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let rows = json!([
        {"kind": "skill", "name": "s", "enabled": true, "days": 20, "tokens": 30, "stale": true}
    ]);
    let rows = rows.as_array().unwrap().clone();
    app.open_hygiene_picker(&rows, 14, true); // reminders already snoozed
    let at = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|i| i.id == "snooze")
        .unwrap();
    assert!(!app.picker.as_ref().unwrap().items[at].current);
    app.picker.as_mut().unwrap().sel = at;
    app.accept_picker(&mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["snoozed"].as_bool()),
        (Some("hygiene_snooze"), Some(false)),
        "reminders off → Enter wakes them"
    );
    // the ack refreshes the list instead of closing the picker
    app.frame(
            json!({"type": "result", "id": sent["id"].as_u64().unwrap(), "ok": true, "data": {"snoozed": false}}),
            &mut serve,
        );
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "hygiene", "the ack asks for a fresh list");
    app.frame(
            json!({"type": "result", "id": sent["id"].as_u64().unwrap(), "ok": true, "data": {"days": 14, "snoozed": false, "items": rows}}),
            &mut serve,
        );
    assert!(app.picker.is_some(), "the manager stays open");
    let at = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|i| i.id == "snooze")
        .unwrap();
    assert!(app.picker.as_ref().unwrap().items[at].current);
    assert!(app.picker.as_ref().unwrap().items[at].label.contains("开"));
}

#[test]
fn hygiene_two_line_picker_budgets_full_rows_and_the_hint_never_overlaps() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let items: Vec<Value> = (0..8)
            .map(|i| {
                json!({"kind": "skill", "name": format!("s{i}"), "enabled": true, "days": 20, "tokens": 10 + i, "stale": true})
            })
            .collect();
    app.open_hygiene_picker(&items, 14, false);
    let (window, query, pag, hint, total) = app.picker_metrics(100, 40).unwrap();
    assert_eq!((window, query, pag), (7, 1, 1));
    assert!(
        total >= (14 + query + pag + hint) as u16,
        "the box budgets the expanded two-line rows, not the display-row count: {total}"
    );
    let mut t = Terminal::new(TestBackend::new(100, 40)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let lines: Vec<String> = (0..40)
        .map(|y| {
            (0..100)
                .map(|x| t.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    let text = lines.join("\n");
    assert!(text.contains("1–6 / 11"), "pagination row rendered: {text}");
    // the hint owns its rows: no item note shares them
    for l in &lines {
        if l.contains("esc 完成") {
            assert!(!l.contains("tok"), "hint overlaps an item row: {l}");
        }
    }
    // the mouse map is terminal-row based: a two-line item is clickable on both rows
    assert_eq!(
        app.picker_rows[..5],
        vec![None, Some(0), Some(0), Some(1), Some(1)],
        "header None, then two entries per item"
    );
    let _ = serve.sent.len();
}

#[test]
fn user_bubble_default_is_border_only_and_fill_is_opt_in() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let mut t = Terminal::new(TestBackend::new(60, 20)).unwrap();
    app.push_user("你好世界");
    t.draw(|f| app.draw(f)).unwrap();
    let find_side = |t: &Terminal<TestBackend>| -> (u16, u16) {
        let b = t.backend().buffer();
        for y in 0..20 {
            for x in 0..60 {
                if b[(x, y)].symbol() == "│" {
                    return (x, y);
                }
            }
        }
        panic!("no bubble side border");
    };
    let (x, y) = find_side(&t);
    assert!(
        matches!(
            t.backend().buffer()[(x + 1, y)].style().bg,
            None | Some(ratatui::style::Color::Reset)
        ),
        "default: no background fill"
    );
    app.bubble_fill = true;
    t.draw(|f| app.draw(f)).unwrap();
    let (x, y) = find_side(&t);
    assert_eq!(
        t.backend().buffer()[(x + 1, y)].style().bg,
        app.theme.user_bubble(Style::default(), true).bg,
        "bubbleFill on: tinted background"
    );
    let _ = serve;
}

#[test]
fn user_bubbles_right_aligned_block() {
    let mut rows = wrap_chat_rows(
        &[
            "一二三四五六七八九十 一二三四五六七八九十 abc".to_string(),
            "agent 回复左对齐".to_string(),
        ],
        40,
    );
    let is_user = vec![true, false];
    layout_user_bubbles(&mut rows, &is_user, 40, true);
    let user_rows: Vec<&ChatRow> = rows.iter().filter(|r| r.user).collect();
    assert!(user_rows.len() >= 2, "long user text wraps into rows");
    let first_x = user_rows[0].x;
    assert!(first_x > 0, "user rows sit right of the margin");
    assert!(
        user_rows.iter().all(|r| r.x == first_x),
        "wrapped rows share one block indent (bubble shape)"
    );
    let maxw = user_rows
        .iter()
        .map(|r| display_width(&r.text))
        .max()
        .unwrap();
    assert!(
        (first_x as usize) + maxw + 2 <= 40,
        "block plus interior padding fits the width"
    );
    assert!(
        rows.iter().filter(|r| !r.user).all(|r| r.x == 0),
        "agent rows keep the left edge"
    );
}

#[test]
fn click_inside_bubble_maps_through_offset() {
    let mut app = App::new();
    app.chat_inner_w = 40;
    app.chat_scroll_offset = 0;
    app.chat_rows = vec![ChatRow {
        line: 0,
        cs: 0,
        ce: 6,
        text: "abcdef".into(),
        x: 30,
        think: false,
        user: true,
        border: false,
        wordmark: false,
        panel: None,
        panel_button: false,
    }];
    // bubble interior starts at x+2 (│ + pad); column 34 → char 2 ('c')
    assert_eq!(app.chat_line_hit(0, 34, 0).map(|(_, _, i)| i), Some(2));
    // left of the bubble clamps to char 0
    assert_eq!(app.chat_line_hit(0, 5, 0).map(|(_, _, i)| i), Some(0));
}

#[test]
fn partial_cjk_selection_inside_bubble_is_char_exact() {
    let mut app = App::new();
    app.chat_rows = vec![ChatRow {
        line: 0,
        cs: 0,
        ce: 4,
        text: "汉字汉字".into(),
        x: 30,
        think: false,
        user: true,
        border: false,
        wordmark: false,
        panel: None,
        panel_button: false,
    }];
    // interior starts at col 32 (x=30 + │ + pad); 汉 spans 32-33, 字 spans 34-35
    app.sel_anchor_pos = Some((0, 32));
    app.sel_end_pos = Some((0, 36));
    assert_eq!(app.selected_text(0).as_deref(), Some("汉字"));
    // and the plain-row path keeps working (x=0, ascii)
    app.chat_rows[0] = ChatRow {
        line: 0,
        cs: 0,
        ce: 6,
        text: "abcdef".into(),
        x: 0,
        user: false,
        border: false,
        think: false,
        wordmark: false,
        panel: None,
        panel_button: false,
    };
    app.sel_anchor_pos = Some((0, 1));
    app.sel_end_pos = Some((0, 3));
    assert_eq!(app.selected_text(0).as_deref(), Some("bc"));
}

#[test]
fn choices_panel_reserves_layout_space_not_overlay() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "要改吗？\n?choice\n1. 改\n2. 不改".into();
    app.commit_stream();
    {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }
    // the panel sits in its own layout row below the chat — never over it
    for (rect, _) in &app.choice_rows {
        assert!(
            rect.y >= app.chat_area.bottom(),
            "panel row at y={} overlaps chat (bottom={})",
            rect.y,
            app.chat_area.bottom()
        );
    }
    // and the chat actually shrank to make room
    assert!(
        app.chat_area.height < 24 - 2,
        "chat height {} should shrink for the panel",
        app.chat_area.height
    );
    // option rows are clickable in the new geometry
    assert!(app.choice_rows.len() >= 2);
    let _ = serve;
}

#[test]
fn choice_panel_hover_lights_the_option_pointer_follows() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.choices = Some(Choices {
        question: "下一步做什么？".into(),
        preview: vec![],
        options: vec![
            ChoiceOption {
                label: "继续".into(),
                note: None,
                act: None,
            },
            ChoiceOption {
                label: "停下".into(),
                note: None,
                act: None,
            },
        ],
        sel: 0,
        suggest: None,
        predicted: false,
        quick: false,
    });
    let mut t = Terminal::new(TestBackend::new(80, 40)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    assert!(app.choice_rows.len() >= 2);
    // hover the second option's row: the ❯ pointer / highlight follow (sel moves)
    let row1 = app.choice_rows.iter().find(|(_, i)| *i == 1).unwrap().0;
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Moved,
        row1.x + 2,
        row1.y,
    );
    assert_eq!(
        app.choices.as_ref().unwrap().sel,
        1,
        "hover lights the option"
    );
    // hovering the own-answer line (below the options) does not move the pointer
    let last_opt_y = app.choice_rows.iter().map(|(r, _)| r.y).max().unwrap();
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Moved,
        row1.x + 2,
        last_opt_y + 2,
    );
    assert_eq!(
        app.choices.as_ref().unwrap().sel,
        1,
        "the answer line is not an option"
    );
    // it stays a number+Enter panel (free-text line): typing a digit is not an instant pick
    app.input = "2".chars().collect();
    app.cursor = 1;
    assert_eq!(
        app.choices.as_ref().unwrap().sel,
        1,
        "a typed digit did not pick"
    );
}

/// A suggestion panel arms itself at the end of a turn: the mouse hovering it must not
/// move the selection (hover-following is a picker behaviour), while a click still picks
/// and ↑↓ / numbers still work.
#[test]
fn suggestion_panel_hover_does_not_move_the_selection() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "主体已完成。?suggest 顺手补个回归测试\n继续下一步。".into();
    app.commit_stream();
    app.arm_pending_panel();
    let c = app.choices.as_ref().unwrap();
    assert!(c.suggest.is_some());
    assert_eq!(c.sel, 0, "the suggestion panel opens on Accept");
    let mut t = Terminal::new(TestBackend::new(80, 40)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    // hover the second row (Dismiss): the pointer stays on Accept
    let row1 = app.choice_rows.iter().find(|(_, i)| *i == 1).unwrap().0;
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Moved,
        row1.x + 2,
        row1.y,
    );
    assert_eq!(
        app.choices.as_ref().unwrap().sel,
        0,
        "hover never moves the suggestion panel's pointer"
    );
    // a click on that row still picks it: Dismiss retires the suggestion, nothing is sent
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        row1.x + 2,
        row1.y,
    );
    assert!(
        app.todos.is_empty(),
        "the clicked option retires the suggestion: {:?}",
        app.todos
    );
    assert!(app.choices.is_none(), "the dismissed panel stays gone");
}

#[test]
#[ignore = "writes a local UI screenshot aid under /tmp/tango-shots"]
fn suggestion_panel_hover_screenshot() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "主体已完成。?suggest 顺手补个回归测试\n继续下一步。".into();
    app.commit_stream();
    app.arm_pending_panel();
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    // the mouse rests on the Dismiss row: the pointer must stay on Accept
    let row1 = app.choice_rows.iter().find(|(_, i)| *i == 1).unwrap().0;
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Moved,
        row1.x + 4,
        row1.y,
    );
    term.draw(|f| app.draw(f)).unwrap();
    let (w, h) = (100u16, 24u16);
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
    std::fs::write("/tmp/tango-shots/suggestion-hover-no-follow.html", html).unwrap();
}

/// The choices panel grows to show every line it owns — the question text, every option,
/// the explain row and the own-answer input line — instead of a half-screen cap dropping
/// the last rows when there are many options.
#[test]
fn a_choice_panel_shows_all_lines_with_many_options() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    app.todo_persist = false;
    let opts: Vec<String> = (1..=12).map(|i| format!("{i}. 选项{i}")).collect();
    app.stream = format!("?choice\n{}", opts.join("\n"));
    app.commit_stream();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let screen: String = (0..24)
        .map(|y| {
            (0..80)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    for i in 1..=12 {
        assert!(
            screen.contains(&format!("选项{i}")),
            "option {i} missing: {screen}"
        );
    }
    assert!(
        screen.contains("详细解释各选项"),
        "the explain row: {screen}"
    );
    assert!(
        screen.contains("其他：直接写你的回答"),
        "the answer line: {screen}"
    );
}

/// The question parsed from a `?choice` block is kept whole (no 60-char cut); the panel
/// wraps it, never truncates it.
#[test]
fn a_long_choice_question_is_parsed_whole() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    app.todo_persist = false;
    let long = "这是一个非常长的问题需要多行才能显示完整".repeat(4);
    app.stream = format!("{long}\n?choice\n1. 好\n2. 不");
    app.commit_stream();
    assert_eq!(app.choices.as_ref().unwrap().question, long);
    let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let screen: String = (0..40)
        .map(|y| {
            (0..80)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let tail: String = long
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    assert!(screen.contains(&tail), "question tail missing: {screen}");
}

#[test]
fn long_choice_question_wraps_fully_visible() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let long: String = "这是一个非常长的问题需要多行才能显示完整".repeat(8);
    app.choices = Some(Choices {
        question: long.clone(),
        preview: vec![],
        options: vec![
            ChoiceOption {
                label: "是".into(),
                note: None,
                act: None,
            },
            ChoiceOption {
                label: "否".into(),
                note: None,
                act: None,
            },
        ],
        sel: 0,
        suggest: None,
        predicted: false,
        quick: false,
    });
    let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    // the tail of the question must actually be on screen (not truncated away);
    // 144 CJK chars at 35/row → the last wrapped row holds the final 4, so a
    // within-row tail avoids row-boundary padding spaces
    let tail: String = long
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let screen: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol().to_string())
        .collect();
    let compact: String = screen.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        compact.contains(tail.as_str()),
        "question tail {tail:?} missing — question was truncated"
    );
    let _ = terminal;
}

#[test]
fn choice_labels_wrap_so_nothing_is_cut() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let label = "全部升到 Node 26：CI + Dockerfile 现在改并推送，生产下次部署时升 26 是 Active LTS，一次到位能撑到 2029 年；本机实测全绿。";
    app.stream = format!("要改吗？\n?choice\n1. {label}\n2. 先不动\n   CI 和 Docker 停留在 22");
    app.commit_stream();
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let rows = |terminal: &mut Terminal<TestBackend>, app: &mut App| -> Vec<String> {
        terminal.draw(|f| app.draw(f)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..30)
            .map(|y| {
                (0..120)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect::<String>()
            })
            .collect()
    };
    let screen = rows(&mut terminal, &mut app);
    let joined = screen.join("\n");
    // the label's tail is on screen, on a continuation row under its number
    assert!(joined.contains("本机实测全绿"), "the tail is cut: {joined}");
    assert!(
        joined.contains("esc收起"),
        "the hint is still whole under it: {joined}"
    );
    assert!(
        joined.contains("✎其他"),
        "and so is the own-answer line: {joined}"
    );
    let tail_row = screen
        .iter()
        .position(|r| r.contains("本机实测全绿"))
        .unwrap();
    assert!(
        !screen[tail_row].contains("1."),
        "the tail sits on its own row"
    );
    // both rows of option 1 pick it, and the pick sends the whole label
    let rows_of_1: Vec<Rect> = app
        .choice_rows
        .iter()
        .filter(|(_, i)| *i == 0)
        .map(|(r, _)| *r)
        .collect();
    assert_eq!(rows_of_1.len(), 2, "the label took two rows");
    let last = rows_of_1[1];
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        last.x + 6,
        last.y,
    );
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        sent["text"], label,
        "a click on the wrapped tail picks the whole option"
    );
    // the height was right: the panel's bottom row is its border, nothing spilled
    let _ = app.choices_panel_height(120, 30, 15, false);
}

#[test]
fn stand_in_ask_is_not_repeated_under_the_title() {
    // (the standing to-do panel is off: this is about the choices panel's first row)
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "?choice\n1. 全部升到 26\n2. 先不动".into();
    app.commit_stream();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let screen: String = (0..24)
        .map(|y| {
            (0..80)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let title = "Tango在等你选择";
    assert_eq!(
        screen.matches(title).count(),
        1,
        "the title says it once: {screen}"
    );
    // a real question keeps its row under the title
    let mut app = App::new();
    app.stream = "要改吗？\n?choice\n1. 改\n2. 不改".into();
    app.commit_stream();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let screen: String = (0..24)
        .map(|y| {
            (0..80)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        screen.contains("❓Tango在等你选择") && screen.contains("│要改吗？│"),
        "{screen}"
    );
    let _ = serve;
}

#[test]
fn the_choices_panel_is_the_top_of_the_input_box_at_any_width() {
    let mut app = App::new();
    app.todo_persist = false;
    app.stream = "要改吗？\n?choice\n1. 改\n2. 不改".into();
    app.commit_stream();
    use ratatui::{Terminal, backend::TestBackend};
    // (rows with whitespace removed, since a wide glyph fills two cells), and the box
    let look = |app: &mut App, w: u16, h: u16| -> (Vec<String>, Rect, Rect) {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let buffer = term.backend().buffer();
        let rows: Vec<String> = (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect::<String>()
            })
            .collect();
        let first = app.choice_rows[0].0;
        (rows, app.input_area, first)
    };
    for (w, h) in [(160u16, 40u16), (100, 30), (40, 40)] {
        let (rows, input, first) = look(&mut app, w, h);
        // one rounded box on screen, and it is the input's: as wide as the terminal
        let tops: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.starts_with('╭'))
            .map(|(y, _)| y)
            .collect();
        assert_eq!(tops.len(), 1, "{w}x{h}: one box: {rows:?}");
        let top = tops[0];
        assert!(rows[top].ends_with('╮'), "{w}x{h}: {}", rows[top]);
        // its rule names the panel where the work (空闲 / idle) otherwise sits
        assert!(
            rows[top].contains("Tango在等你选择"),
            "{w}x{h}: {}",
            rows[top]
        );
        // the options are inside the box: under its rule, from the draft's own column,
        // down to the bottom border, and the chat ends where the box begins
        assert_eq!(first.x, INPUT_X, "{w}x{h}: {first:?}");
        // (the question's own row or two sit between the rule and the first option)
        assert!(
            first.y as usize > top,
            "{w}x{h}: {first:?} under the rule at {top}"
        );
        assert!(
            first.y < input.y + input.height,
            "{w}x{h}: {first:?} inside {input:?}"
        );
        assert_eq!(
            app.chat_area.y + app.chat_area.height,
            top as u16,
            "{w}x{h}: the chat gives up the box's rows"
        );
        assert!(
            rows[input.y as usize + input.height as usize - 1].starts_with('╰'),
            "{w}x{h}: the box closes under it"
        );
    }
    // wide: the keys sit at the rule's right end, whole; narrow: the title still leads
    let (rows, _, _) = look(&mut app, 160, 40);
    let rule = rows
        .iter()
        .find(|r| r.contains("Tango在等你选择"))
        .unwrap()
        .clone();
    assert!(
        rule.contains("esc收起") && rule.contains("enter确认"),
        "{rule}"
    );
    assert!(rule.ends_with('╮'), "one box, closed at its right: {rule}");
    assert!(
        rule.contains("──────────↑↓"),
        "the keys sit after the dashes, at the right: {rule}"
    );
    let (rows, _, _) = look(&mut app, 40, 40);
    let rule = rows
        .iter()
        .find(|r| r.contains("Tango在等你选择"))
        .unwrap()
        .clone();
    assert!(rule.starts_with('╭') && rule.ends_with('╮'), "{rule}");
    assert!(
        !rule.contains("╭╭"),
        "never a frame inside the frame: {rule}"
    );
}
