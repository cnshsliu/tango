use super::*;

#[test]
fn a_run_of_tool_calls_folds_into_one_summary_row_under_the_turn_header() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    with_lang(crate::lang::Lang::En, || {
        app.user_bubble = false;
        app.push_user("look up the dashboard");
        app.handle(
            Event::Server(
                0,
                json!({"type":"stream","event":{"type":"text","delta":"Opening it now."}}).into(),
            ),
            &mut serve,
        );
        app.handle(
            Event::Server(0, json!({"type":"message"}).into()),
            &mut serve,
        );
        tool_done(
            &mut app,
            &mut serve,
            "a",
            "read_file",
            json!({"path":"x"}),
            true,
        );
        tool_done(
            &mut app,
            &mut serve,
            "b",
            "web_search",
            json!({"query":"dash"}),
            true,
        );
        tool_done(
            &mut app,
            &mut serve,
            "c",
            "bash",
            json!({"command":"ls"}),
            true,
        );
        // while the turn runs the header shows its age so far
        app.busy = true;
        app.turn_started = Some(std::time::Instant::now() - std::time::Duration::from_secs(9));
        assert_eq!(texts(&app)[1], "Working 9s ⌄");
        app.busy = false;
        app.turn_started = None;
        turn_ends(&mut app, &mut serve, 35);
        let shown = texts(&app);
        assert_eq!(shown.len(), 7, "{shown:?}");
        assert_eq!(
            shown[6], "",
            "a run summary that ends the chat gets an empty row under it"
        );
        app.push("Done.", Tone::Text);
        let after = texts(&app);
        assert_eq!(
            after[after.len() - 2..],
            [
                "🔧 Used 1 tool, searched 1 time, and ran 1 command ✓".to_string(),
                "Done.".to_string()
            ],
            "text after it takes the gap's place"
        );
        app.lines.pop();
        assert_eq!(shown[0], "❯ look up the dashboard");
        assert_eq!(shown[1], "Worked for 35s ⌄", "level 2: the turn's header");
        assert!(
            shown[2].chars().all(|c| c == '─') && shown[2].len() >= 10,
            "the rule: {}",
            shown[2]
        );
        assert_eq!(shown[3], "Opening it now.", "the reply's text stays");
        assert_eq!(shown[4], "[Copy]", "the finished reply gets a Copy button");
        assert_eq!(
            shown[5],
            "🔧 Used 1 tool, searched 1 time, and ran 1 command ✓"
        );
        assert!(
            !shown.iter().any(|t| t.starts_with("⚙")),
            "the run's rows are folded"
        );
    });
}

#[test]
fn the_watched_turn_keeps_its_run_rows_open_until_the_next_prompt() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    with_lang(crate::lang::Lang::En, || {
        app.user_bubble = false;
        let enter = crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        app.input = "q".chars().collect();
        app.key(enter, &mut serve);
        assert_eq!(
            app.open_turn,
            app.last_prompt(),
            "the new prompt is the watched turn"
        );
        // the block above the input only grows: a fold under the reader's eyes would
        // shorten it, and everything above it would jump down
        use ratatui::{Terminal, backend::TestBackend};
        let mut t = Terminal::new(TestBackend::new(80, 30)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let mut last = app.chat_rows.len();
        for (id, name, input) in [
            ("a", "read_file", json!({"path": "x"})),
            ("b", "bash", json!({"command": "ls"})),
            ("c", "read_file", json!({"path": "y"})),
            ("d", "bash", json!({"command": "pwd"})),
        ] {
            tool_done(&mut app, &mut serve, id, name, input, true);
            t.draw(|f| app.draw(f)).unwrap();
            let now = app.chat_rows.len();
            assert!(
                now >= last,
                "the block only grows {last} → {now}: {:?}",
                texts(&app)
            );
            last = now;
        }
        // the same holds while the answer streams in under the run
        for delta in [
            "A line of prose that wraps at eighty ",
            "columns and keeps going.",
        ] {
            app.handle(
                Event::Server(
                    0,
                    json!({"type":"stream","event":{"type":"text","delta":delta}}).into(),
                ),
                &mut serve,
            );
            t.draw(|f| app.draw(f)).unwrap();
            let now = app.chat_rows.len();
            assert!(now >= last, "the block only grows {last} → {now}");
            last = now;
        }
        let shown = texts(&app);
        assert!(
            shown.iter().any(|t| t.starts_with("⚙ read_file")),
            "the run stays open: {shown:?}"
        );
        // the summary row is there beside them, so the run is still one click away
        let summary = shown
            .iter()
            .position(|t| t.starts_with("🔧"))
            .expect("summary row");
        assert!(shown[summary].ends_with('⌄'), "{:?}", shown[summary]);
        // alt+g on the watched run folds it by hand, and opens it again
        let alt = |c: char| crossterm::event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
        app.key(alt('g'), &mut serve);
        assert!(
            !texts(&app).iter().any(|t| t.starts_with("⚙ ")),
            "{:?}",
            texts(&app)
        );
        app.key(alt('g'), &mut serve);
        assert!(
            texts(&app).iter().any(|t| t.starts_with("⚙ ")),
            "{:?}",
            texts(&app)
        );
        // the next prompt folds the turn the user has moved on from
        turn_ends(&mut app, &mut serve, 35);
        app.input = "q2".chars().collect();
        app.key(enter, &mut serve);
        let shown = texts(&app);
        assert!(
            !shown.iter().any(|t| t.starts_with("⚙ ")),
            "the finished turn folds: {shown:?}"
        );
        assert!(shown.iter().any(|t| t.starts_with("🔧")), "{shown:?}");
    });
}

#[test]
fn double_click_opens_the_run_and_folds_the_turn() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    with_lang(crate::lang::Lang::En, || {
        app.user_bubble = false;
        app.push_user("q");
        tool_done(
            &mut app,
            &mut serve,
            "a",
            "read_file",
            json!({"path":"x"}),
            true,
        );
        tool_done(
            &mut app,
            &mut serve,
            "b",
            "bash",
            json!({"command":"ls"}),
            true,
        );
        turn_ends(&mut app, &mut serve, 35);
        // short of 20 rows the wordmark stays out; rows: the prompt, the header, the rule, the summary
        let mut t = Terminal::new(TestBackend::new(80, 19)).unwrap();
        let screen_row = |app: &App, prefix: &str| -> u16 {
            app.chat_rows
                .iter()
                .position(|r| r.text.starts_with(prefix))
                .unwrap() as u16
                - app.chat_scroll_offset as u16
        };
        t.draw(|f| app.draw(f)).unwrap();
        let summary = screen_row(&app, "🔧");
        assert_eq!(
            (screen_row(&app, "❯"), screen_row(&app, "Worked")),
            (0, 1),
            "the header sits right under the prompt"
        );
        dblclick(&mut app, summary, 2);
        let open = texts(&app);
        assert!(
            open.iter().any(|t| t.starts_with("⚙ read_file")),
            "{open:?}"
        );
        assert!(open.iter().any(|t| t.starts_with("⚙ bash")), "{open:?}");
        assert!(
            open[3].ends_with("command ⌄"),
            "the open run's summary: {open:?}"
        );
        t.draw(|f| app.draw(f)).unwrap();
        let summary = screen_row(&app, "🔧");
        app.chat_last_click = None; // a new double-click, not the third press of the last one
        dblclick(&mut app, summary, 2);
        assert!(
            !texts(&app).iter().any(|t| t.starts_with("⚙")),
            "folded again"
        );
        t.draw(|f| app.draw(f)).unwrap();
        // the header folds the whole reply to its one row (level 1), and opens it again
        let header = screen_row(&app, "Worked");
        app.chat_last_click = None;
        dblclick(&mut app, header, 2);
        assert_eq!(
            texts(&app),
            vec!["❯ q".to_string(), "Worked for 35s ›".to_string()]
        );
        t.draw(|f| app.draw(f)).unwrap();
        let header = screen_row(&app, "Worked");
        app.chat_last_click = None;
        dblclick(&mut app, header, 2);
        assert_eq!(texts(&app).len(), 5, "{:?}", texts(&app));
    });
}

#[test]
fn a_lone_call_keeps_its_row_and_a_running_one_stays_visible() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    with_lang(crate::lang::Lang::En, || {
        app.user_bubble = false;
        app.push_user("q");
        tool_done(
            &mut app,
            &mut serve,
            "a",
            "read_file",
            json!({"path":"x"}),
            true,
        );
        turn_ends(&mut app, &mut serve, 3);
        assert!(
            texts(&app).iter().any(|t| t.starts_with("⚙ read_file")),
            "a lone call is its own row"
        );
        // a second call starts: with one finished call there is nothing to fold yet
        app.busy = true;
        app.turn_started = Some(std::time::Instant::now());
        app.handle(
            Event::Server(
                0,
                json!({"type":"stream","event":{"type":"tool_call_start","id":"b","name":"bash"}})
                    .into(),
            ),
            &mut serve,
        );
        let shown = texts(&app);
        assert!(
            shown.iter().any(|t| t.starts_with("⚙ read_file"))
                && shown.iter().any(|t| t.starts_with("⚙ bash …")),
            "{shown:?}"
        );
        // thinking that arrives while the call runs stays a row too
        app.handle(
            Event::Server(
                0,
                json!({"type":"stream","event":{"type":"thinking","delta":"while it runs"}}).into(),
            ),
            &mut serve,
        );
        app.handle(
            Event::Server(0, json!({"type":"message"}).into()),
            &mut serve,
        );
        let shown = texts(&app);
        assert!(
            shown.iter().any(|t| t.contains("while it runs")),
            "{shown:?}"
        );
        // the result lands: two finished calls fold, the thinking after the last one stays
        tool_done(
            &mut app,
            &mut serve,
            "b",
            "bash",
            json!({"command":"ls"}),
            true,
        );
        let shown = texts(&app);
        assert!(
            shown
                .iter()
                .any(|t| t == "🔧 Used 1 tool and ran 1 command ✓"),
            "{shown:?}"
        );
        assert!(!shown.iter().any(|t| t.starts_with("⚙")), "{shown:?}");
        assert!(
            shown.iter().any(|t| t.contains("while it runs")),
            "{shown:?}"
        );
    });
}

#[test]
fn alt_f_folds_the_newest_turn_and_alt_g_toggles_the_newest_run() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    with_lang(crate::lang::Lang::En, || {
        app.user_bubble = false;
        app.push_user("q");
        tool_done(
            &mut app,
            &mut serve,
            "a",
            "read_file",
            json!({"path":"x"}),
            true,
        );
        tool_done(
            &mut app,
            &mut serve,
            "b",
            "bash",
            json!({"command":"ls"}),
            true,
        );
        turn_ends(&mut app, &mut serve, 35);
        let alt = |c: char| crossterm::event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
        app.key(alt('g'), &mut serve);
        assert!(texts(&app).iter().any(|t| t.starts_with("⚙ ")), "open");
        app.key(alt('g'), &mut serve);
        assert!(
            !texts(&app).iter().any(|t| t.starts_with("⚙ ")),
            "folded again"
        );
        app.key(alt('f'), &mut serve);
        assert_eq!(
            texts(&app),
            vec!["❯ q".to_string(), "Worked for 35s ›".to_string()]
        );
        app.key(alt('f'), &mut serve);
        assert_eq!(texts(&app).len(), 5);
        assert!(
            app.keys.matches(Action::FoldTurn, alt('f'))
                && app.keys.matches(Action::FoldRun, alt('g'))
        );
    });
}

#[test]
fn the_summary_counts_in_both_languages_and_marks_a_failed_run() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    with_lang(crate::lang::Lang::En, || {
        app.user_bubble = false;
        app.push_user("q");
        tool_done(
            &mut app,
            &mut serve,
            "a",
            "bash",
            json!({"command":"ls"}),
            true,
        );
        tool_done(
            &mut app,
            &mut serve,
            "b",
            "bash",
            json!({"command":"pwd"}),
            true,
        );
        assert_eq!(
            texts(&app)[1],
            "🔧 Ran 2 commands ✓",
            "one kind of call: no 'Used'"
        );
        app.push_user("q2");
        tool_done(
            &mut app,
            &mut serve,
            "c",
            "read_file",
            json!({"path":"x"}),
            true,
        );
        tool_done(
            &mut app,
            &mut serve,
            "d",
            "read_file",
            json!({"path":"y"}),
            true,
        );
        assert_eq!(texts(&app)[3], "🔧 Used 2 tools ✓");
        app.push_user("q3");
        tool_done(
            &mut app,
            &mut serve,
            "e",
            "read_file",
            json!({"path":"x"}),
            true,
        );
        tool_done(
            &mut app,
            &mut serve,
            "f",
            "bash",
            json!({"command":"false"}),
            false,
        );
        assert_eq!(
            texts(&app)[5],
            "🔧 Used 1 tool and ran 1 command ✗",
            "a failed call marks the run"
        );
    });
    with_lang(crate::lang::Lang::Zh, || {
        app.push_user("q4");
        tool_done(
            &mut app,
            &mut serve,
            "g",
            "read_file",
            json!({"path":"x"}),
            true,
        );
        tool_done(
            &mut app,
            &mut serve,
            "h",
            "web_search",
            json!({"query":"d"}),
            true,
        );
        tool_done(
            &mut app,
            &mut serve,
            "i",
            "bash",
            json!({"command":"ls"}),
            true,
        );
        turn_ends(&mut app, &mut serve, 35);
        let shown = texts(&app);
        assert_eq!(shown.len(), 11, "{shown:?}");
        assert_eq!(shown[7], "用时 35s ⌄", "{shown:?}");
        assert_eq!(
            shown[9], "🔧 使用 1 个工具，搜索 1 次，运行 1 条命令 ✓",
            "{shown:?}"
        );
    });
}

#[test]
fn restored_history_folds_its_runs_but_has_no_turn_header() {
    let mut app = App::new();
    with_lang(crate::lang::Lang::En, || {
        app.user_bubble = false;
        app.load_history(&json!({"total": 4, "items": [
            {"kind": "user", "text": "q"},
            {"kind": "tool", "name": "read_file", "input": {"path": "a"}, "output": ""},
            {"kind": "tool", "name": "bash", "input": {"command": "ls"}, "output": ""},
            {"kind": "assistant", "text": "done"}
        ]}));
        let shown = texts(&app);
        assert_eq!(
            shown,
            vec![
                "❯ q".to_string(),
                "🔧 Used 1 tool and ran 1 command ✓".to_string(),
                "done".to_string(),
                "[Copy]".to_string(),
                "── resumed ──".to_string()
            ]
        );
        // no time to show, so no header to fold by either
        let alt_f = crossterm::event::KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT);
        let mut serve = Serve::mock();
        app.key(alt_f, &mut serve);
        assert!(
            texts(&app).iter().any(|t| t == "done"),
            "nothing was hidden"
        );
    });
}

#[test]
fn the_transcript_keeps_every_row_of_a_folded_run() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    with_lang(crate::lang::Lang::En, || {
        app.push_user("q");
        tool_done(
            &mut app,
            &mut serve,
            "a",
            "bash",
            json!({"command":"ls -la"}),
            true,
        );
        tool_done(
            &mut app,
            &mut serve,
            "b",
            "read_file",
            json!({"path":"x"}),
            true,
        );
        turn_ends(&mut app, &mut serve, 2);
        assert!(texts(&app).iter().any(|t| t.starts_with("🔧 ")));
        app.open_transcript();
        let text = &app.viewer.as_ref().unwrap().text;
        assert!(
            text.contains("⚙ bash ls -la") && text.contains("⚙ read_file x"),
            "{text}"
        );
        assert!(
            !text.contains("🔧"),
            "the transcript has rows, not summaries: {text}"
        );
    });
}

/// [改] and [删] sit next to [并入] on every row of the /queue manager, and the manager
/// is the only place a queued prompt is acted on — the line above the input just counts.
#[test]
fn queued_prompts_can_be_cancelled_and_edited() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    let click = |app: &mut App, serve: &mut Serve, x: u16, y: u16| {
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
    let input_text = |app: &App| app.input.iter().collect::<String>();
    let btn = |app: &App, action: QueueAction| {
        app.queue_buttons
            .iter()
            .find(|(_, a)| *a == action)
            .map(|(r, _)| *r)
            .expect("the manager's button")
    };

    app.local_queue = vec![
        QueuedPrompt::text_only("第一问"),
        QueuedPrompt::text_only("第二问"),
        QueuedPrompt::text_only("第三问"),
    ];
    app.run_slash("/queue", &mut serve);
    terminal.draw(|f| app.draw(f)).unwrap();
    assert!(app.queue_manage, "the manager lists them");
    let n_rows = app.local_queue.len();
    assert_eq!(
        app.queue_buttons
            .iter()
            .filter(|(_, a)| matches!(a, QueueAction::Remove(_)))
            .count(),
        n_rows,
        "one [删] per prompt"
    );
    assert_eq!(
        app.queue_buttons
            .iter()
            .filter(|(_, a)| matches!(a, QueueAction::Edit(_)))
            .count(),
        n_rows,
        "one [改] per prompt"
    );

    // [删] on the second: it leaves the queue, nothing is sent
    let cancel1 = btn(&app, QueueAction::Remove(1));
    click(&mut app, &mut serve, cancel1.x + 1, cancel1.y);
    assert_eq!(
        app.local_queue,
        vec![
            QueuedPrompt::text_only("第一问"),
            QueuedPrompt::text_only("第三问")
        ]
    );
    assert!(serve.sent.is_empty(), "cancel removes; it sends nothing");
    assert!(app.lines.iter().any(|l| l.text.contains("已移除排队 #2")));

    // [改] on the new first: its text returns to the input box; the half-written draft
    // is stashed, not lost, and the manager stays open for the rest
    app.input = "写到一半".chars().collect();
    app.cursor = app.input.len();
    terminal.draw(|f| app.draw(f)).unwrap();
    let edit0 = btn(&app, QueueAction::Edit(0));
    click(&mut app, &mut serve, edit0.x + 1, edit0.y);
    assert_eq!(app.local_queue, vec![QueuedPrompt::text_only("第三问")]);
    assert_eq!(input_text(&app), "第一问");
    let stashed: String = app.stashed_drafts.last().unwrap().input.iter().collect();
    assert_eq!(stashed, "写到一半", "the draft went to the stash");
    assert!(serve.sent.is_empty(), "edit does not send");
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("排队 #1") && l.text.contains("输入框"))
    );

    // with the box emptied, `e` edits the selected row — keyboard and mouse agree
    app.input.clear();
    app.cursor = 0;
    app.queue_manage = true;
    terminal.draw(|f| app.draw(f)).unwrap();
    assert!(
        app.queue_buttons
            .iter()
            .any(|(_, a)| *a == QueueAction::Edit(0)),
        "an Edit button per row"
    );
    app.handle(
        Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('e'),
            KeyModifiers::NONE,
        )),
        &mut serve,
    );
    assert!(app.local_queue.is_empty());
    assert!(
        !app.queue_manage,
        "the manager closes once the queue is empty"
    );
    assert_eq!(input_text(&app), "第三问");

    // With one draft already stashed, another non-empty box simply adds a stack entry;
    // editing the queued prompt is no longer blocked.
    app.local_queue = vec![QueuedPrompt::text_only("第四问")];
    app.input = "还在写".chars().collect();
    app.queue_manage = true;
    terminal.draw(|f| app.draw(f)).unwrap();
    let edit0 = btn(&app, QueueAction::Edit(0));
    click(&mut app, &mut serve, edit0.x + 1, edit0.y);
    assert!(app.local_queue.is_empty());
    assert_eq!(input_text(&app), "第四问");
    assert_eq!(app.stashed_drafts.len(), 2);

    app.clear_input();
    app.toggle_draft_stash();
    assert_eq!(input_text(&app), "还在写", "the newest draft pops first");
    app.clear_input();
    app.toggle_draft_stash();
    assert_eq!(
        input_text(&app),
        "写到一半",
        "the older draft is still intact"
    );
}

#[test]
fn one_shot_model_prefixes_send_only_that_prompt_with_the_model() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.arg_groups = vec!["smart".into(), "fast".into()];
    app.arg_models = vec!["ruaara/qwen4-35b-a3b".into()];

    let send = |app: &mut App, serve: &mut Serve, line: &str| -> Value {
        app.input = line.chars().collect();
        app.cursor = app.input.len();
        app.send_prompt(serve);
        serde_json::from_str(serve.sent.last().unwrap()).unwrap()
    };

    // /model <id> <prompt>: one round on that model; the prompt is what reaches serve
    let sent = send(
        &mut app,
        &mut serve,
        "/model ruaara/qwen4-35b-a3b fix the tests",
    );
    assert_eq!(sent["cmd"], "prompt");
    assert_eq!(sent["text"], "fix the tests");
    assert_eq!(sent["oneShotModel"], "ruaara/qwen4-35b-a3b");
    assert_eq!(
        app.prompt_history.last().unwrap(),
        "/model ruaara/qwen4-35b-a3b fix the tests"
    );

    // /smart and /fast name their config groups
    let sent = send(&mut app, &mut serve, "/smart think hard");
    assert_eq!(sent["text"], "think hard");
    assert_eq!(sent["oneShotModel"], "smart");
    let sent = send(&mut app, &mut serve, "/fast quick one");
    assert_eq!(sent["text"], "quick one");
    assert_eq!(sent["oneShotModel"], "fast");

    // /lastmodel before any one-shot ran: warn, and the prompt uses the session model
    let before = serve.sent.len();
    let sent = send(&mut app, &mut serve, "/lastmodel hello");
    assert_eq!(sent["text"], "hello");
    assert!(sent.get("oneShotModel").is_none());
    assert!(serve.sent.len() > before);
    assert!(app.lines.iter().any(|l| {
        l.text
            .contains(t("还没有单次切换过的模型", "no one-shot model remembered"))
    }));

    // a notice from serve remembers the resolved model; /lastmodel reuses it
    app.frame(
        json!({"type": "notice", "text": "one-shot", "oneShotModel": "mock/b"}),
        &mut serve,
    );
    assert_eq!(app.last_one_shot_model, "mock/b");
    let sent = send(&mut app, &mut serve, "/lastmodel again");
    assert_eq!(sent["text"], "again");
    assert_eq!(sent["oneShotModel"], "mock/b");

    // hello restores the remembered model after /restart
    let mut fresh = App::new();
    fresh.frame(
        json!({"type": "hello", "model": "mock/a", "lastOneShotModel": "mock/c"}),
        &mut serve,
    );
    assert_eq!(fresh.last_one_shot_model, "mock/c");

    // the existing switches stay switches, not one-shot prompts
    let sent = send(&mut app, &mut serve, "/model ruaara/qwen4-35b-a3b high");
    assert_eq!(sent["cmd"], "set_model");
    assert_eq!(sent["modelId"], "ruaara/qwen4-35b-a3b");
    assert_eq!(sent["effort"], "high");
    let sent = send(&mut app, &mut serve, "/model zhi glm 5.4");
    assert_eq!(sent["cmd"], "set_model");

    // a bare shortcut says how to use it
    let n = app.lines.len();
    app.input = "/smart".chars().collect();
    app.cursor = app.input.len();
    app.send_prompt(&mut serve);
    assert!(app.lines.len() > n);
    assert!(app.lines.iter().any(|l| l.text.contains("/smart")));
    let last: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_ne!(last["cmd"], "prompt", "nothing was sent as a prompt");
}
