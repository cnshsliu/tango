use super::*;

#[test]
fn tab_amends_choice_into_input() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "要改吗？\n?choice\n1. 现在就改\n2. 不改".into();
    app.commit_stream();
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &mut serve,
    );
    let typed: String = app.input.iter().collect();
    assert_eq!(
        typed, "关于要改吗，Tango 在等你选择: ",
        "tab preloads the ask as a lead-in ending in \": \" for the user's own answer"
    );
    assert_eq!(
        app.cursor,
        app.input.len(),
        "the cursor sits after the lead-in, ready for the answer"
    );
    assert!(
        app.choices_collapsed,
        "panel steps aside while the user writes"
    );
    assert!(
        app.choices.is_some() && app.todos.len() == 1,
        "the ask itself is not answered by amending"
    );
}

#[test]
fn tab_lead_in_follows_the_conversations_language() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // an English conversation: the ask and Tab's lead-in are English too
    app.push_user("Refactor the parser and add tests");
    app.stream = "Ship it now?\n?choice\n1. Yes\n2. No".into();
    app.commit_stream();
    assert_eq!(
        app.choices.as_ref().unwrap().question,
        "Ship it now?",
        "the model's own question is kept as written"
    );
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &mut serve,
    );
    let typed: String = app.input.iter().collect();
    assert_eq!(
        typed,
        "About: Ship it now Tango is waiting for your choice: "
    );

    // no question before ?choice: a stand-in label in the conversation's language
    let mut app = App::new();
    app.push_user("Deploy next?");
    app.stream = "?choice\n1. staging\n2. production".into();
    app.commit_stream();
    assert_eq!(
        app.choices.as_ref().unwrap().question,
        "Tango is waiting for your choice"
    );
    assert_eq!(app.choice_title(), "❓ Tango is waiting for your choice");
    app.ascii = true;
    assert_eq!(app.choice_title(), "? Tango is waiting for your choice");
    let typed = App::amend_lead(&app.choices.as_ref().unwrap().question, app.chat_language());
    assert_eq!(typed, "Tango is waiting for your choice: ");

    // Chinese again once the user writes Chinese
    let mut app = App::new();
    app.push_user("开始吧");
    app.stream = "?choice\n1. 好\n2. 不了".into();
    app.commit_stream();
    assert_eq!(app.choice_title(), "❓ Tango 在等你选择");
    assert_eq!(
        App::amend_lead("Tango 在等你选择", app.chat_language()),
        "Tango 在等你选择: "
    );

    // no user prompt at all: the default wording
    let app = App::new();
    assert_eq!(
        App::amend_lead("", app.chat_language()),
        "Tango 在等你选择: "
    );
}

#[test]
fn a_tab_lead_in_is_not_sent_only_the_answer_is() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push_user("重构解析器");
    app.stream = "现在就发吗？\n?choice\n1. 发\n2. 不发".into();
    app.commit_stream();
    app.key(KeyCode::Tab.into(), &mut serve);
    // Enter with the lead-in alone: nothing goes out
    app.key(KeyCode::Enter.into(), &mut serve);
    assert!(
        !serve
            .sent
            .iter()
            .any(|m| m.contains("\"cmd\":\"prompt\"") || m.contains("\"cmd\": \"prompt\"")),
        "an empty answer is not sent: {:?}",
        serve.sent
    );
    assert!(app.choices.is_some(), "the ask stays open");
    // with an answer: the model gets the answer alone
    for c in "可以，发吧".chars() {
        app.key(KeyCode::Char(c).into(), &mut serve);
    }
    let typed: String = app.input.iter().collect();
    assert_eq!(typed, "关于现在就发吗，Tango 在等你选择: 可以，发吧");
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: String = serve.sent.concat();
    assert!(sent.contains("可以，发吧"), "the answer goes out: {sent}");
    assert!(
        !sent.contains("Tango 在等你选择"),
        "the lead-in stays in the box: {sent}"
    );
    assert!(
        !sent.contains("关于现在就发吗"),
        "the lead-in stays in the box: {sent}"
    );
    // an answer that repeats the phrase is cut at the first one, not the last
    assert_eq!(
        App::split_tab_lead("关于发吗，Tango 在等你选择: 写一句 Tango 在等你选择: 当例子"),
        ("写一句 Tango 在等你选择: 当例子", true)
    );
}

#[test]
fn own_answer_line_sends_typed_text_as_the_answer() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push_user("重构解析器");
    app.stream = "现在就发吗？\n?choice\n1. 发\n2. 不发".into();
    app.commit_stream();
    // typing neither picks nor collapses: the words are the answer being written
    type_str(&mut app, &mut serve, "先跑一遍测试");
    assert_eq!(typed(&app), "先跑一遍测试");
    assert!(
        app.own_answer_focused(),
        "the panel stays open while the answer is written"
    );
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: String = serve.sent.concat();
    assert!(sent.contains("先跑一遍测试"), "the answer goes out: {sent}");
    assert!(
        !sent.contains("Tango 在等你选择"),
        "the lead-in stays in the box: {sent}"
    );
    assert!(
        !sent.contains("关于现在就发吗"),
        "the lead-in stays in the box: {sent}"
    );
    assert!(app.choices_collapsed, "the panel stepped aside");
    assert!(typed(&app).is_empty(), "the line is empty again");
    // an option number is still a pick: "2" + Enter is option 2, not an answer
    app.busy = false; // the turn the answer started has ended
    app.stream = "现在就发吗？\n?choice\n1. 发\n2. 不发".into();
    app.commit_stream();
    type_str(&mut app, &mut serve, "2");
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: String = serve.sent.concat();
    assert!(sent.contains("不发"), "option 2 picked by number: {sent}");
    assert!(
        !sent.contains("关于现在就发吗"),
        "a pick carries no lead-in: {sent}"
    );
    // a stand-in ask (nothing before ?choice) leads with the waiting phrase alone; the
    // answer still goes out bare, and a number out of range is an answer too
    app.busy = false;
    app.stream = "?choice\n1. a\n2. b".into();
    app.commit_stream();
    type_str(&mut app, &mut serve, "9");
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["text"], "9");
}

#[test]
fn option_number_with_a_supplement_picks_and_carries_it() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push_user("第 3 步补充材料");
    app.stream = "第 3 步补充材料：《承诺书》签字盖章照\n?choice\n1. 我把签好字盖好章的承诺书放到 ~/Reinnova/ 了，文件名是……\n2. 帮我用电子版做\n3. 先到这里".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 1);
    type_str(
        &mut app,
        &mut serve,
        "1 /Users/lucas/Reinnova/互联网信息服务核准承诺书-盖章.pdf",
    );
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    let text = sent["text"].as_str().unwrap();
    assert!(
        text.contains("我把签好字盖好章的承诺书放到 ~/Reinnova/ 了，文件名是……"),
        "the picked option's label goes along: {text}"
    );
    assert!(
        text.contains("\n/Users/lucas/Reinnova/互联网信息服务核准承诺书-盖章.pdf"),
        "the supplement rides on the next line: {text}"
    );
    assert!(
        !text.contains("Tango 在等你选择") && !text.contains("关于第 3 步补充材料"),
        "the lead-in stays in the box: {text}"
    );
    assert!(
        app.choices_collapsed && app.choices.is_none(),
        "the panel steps aside and the ask is answered"
    );
    assert!(
        app.todos.is_empty(),
        "the ask leaves /todo: {:?}",
        app.todos
    );

    // punctuation separators work the same, and the supplement is trimmed
    for (typed, label, note) in [
        ("2，再补一句", "乙", "再补一句"),
        ("3：稍后再说", "丙", "稍后再说"),
        ("1+路径 x", "甲", "路径 x"),
    ] {
        app.busy = false;
        app.stream = "要哪一个？\n?choice\n1. 甲\n2. 乙\n3. 丙".into();
        app.commit_stream();
        type_str(&mut app, &mut serve, typed);
        app.key(KeyCode::Enter.into(), &mut serve);
        let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        let text = sent["text"].as_str().unwrap();
        assert!(
            text.contains(label) && text.ends_with(&format!("\n{note}")),
            "{typed:?} → {text}"
        );
    }

    // a number glued to other characters, or out of range, stays the user's own answer
    for typed in ["1个文件", "9 补充"] {
        app.busy = false;
        app.stream = "?choice\n1. a\n2. b".into();
        app.commit_stream();
        type_str(&mut app, &mut serve, typed);
        app.key(KeyCode::Enter.into(), &mut serve);
        let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        assert_eq!(sent["text"], typed);
    }
}

#[test]
fn an_answer_in_own_words_settles_the_ask_behind_the_panel() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // a suggestion answered in free text must not take the panel again at the end of the
    // turn that answered it (it used to: the suggestion stayed in todo and re-armed)
    app.stream = "主体已完成。?suggest 顺手补个回归测试\n继续下一步。".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 1);
    app.arm_pending_panel(); // what the end of a turn does
    assert!(app.choices.as_ref().is_some_and(|c| c.suggest.is_some()));
    app.key(KeyCode::Tab.into(), &mut serve);
    type_str(&mut app, &mut serve, "好，现在就补");
    app.key(KeyCode::Enter.into(), &mut serve);
    assert!(
        serve.sent.concat().contains("好，现在就补"),
        "the words go out alone"
    );
    assert!(
        app.working_todo.as_deref() == Some("顺手补个回归测试"),
        "the free-text answer also works the suggested task, so a later ?done closes an identical note"
    );
    assert!(
        app.todos.is_empty(),
        "the answered suggestion leaves the todo list: {:?}",
        app.todos
    );
    assert!(
        app.choices.is_none(),
        "and the panel on screen is gone with it"
    );
    // what the end of any later turn does: nothing is left to re-arm
    app.busy = false;
    app.arm_pending_panel();
    assert!(
        app.choices.is_none(),
        "nothing re-arms the panel after that turn"
    );
    // a choice answered on the own-answer line settles the ask the same way
    app.stream = "要改吗？\n?choice\n1. 改\n2. 不改".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 1, "the ask is parked like any other");
    type_str(&mut app, &mut serve, "先跑测试再改");
    app.key(KeyCode::Enter.into(), &mut serve);
    assert!(
        app.todos.is_empty(),
        "the answered ask leaves the todo list: {:?}",
        app.todos
    );
    // a plain message typed with the panel aside is a side question, not an answer
    app.stream = "发吗？\n?choice\n1. 发\n2. 不发".into();
    app.commit_stream();
    app.busy = false;
    app.choices_collapsed = true;
    type_str(&mut app, &mut serve, "先说说风险");
    app.key(KeyCode::Enter.into(), &mut serve);
    assert_eq!(
        app.todos.len(),
        1,
        "a side question does not settle the ask"
    );
}

#[test]
fn own_answer_line_while_busy_queues_like_any_enter() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "要改吗？\n?choice\n1. 改\n2. 不改".into();
    app.commit_stream();
    app.busy = true;
    type_str(&mut app, &mut serve, "改成蓝色");
    app.key(KeyCode::Enter.into(), &mut serve);
    assert!(app.choices_collapsed, "the panel stepped aside");
    let queued = app
        .local_queue
        .last()
        .map(|q| q.text.clone())
        .unwrap_or_default();
    assert!(
        queued.starts_with("关于要改吗，Tango 在等你选择: ") && queued.ends_with("改成蓝色"),
        "queued with Tab's lead-in, as after Tab: {queued}"
    );
    assert!(
        !serve
            .sent
            .iter()
            .any(|m| m.contains("\"cmd\":\"prompt\"") || m.contains("\"cmd\": \"prompt\"")),
        "nothing goes out mid-turn: {:?}",
        serve.sent
    );
    // when the queue drains, the words go out alone and the ask is settled — the
    // panel does not come back for it at the end of that turn
    assert_eq!(app.todos.len(), 1, "until then the ask stays parked");
    let queued = app.local_queue.remove(0);
    app.busy = false;
    app.submit_text(&mut serve, queued.text, queued.images);
    let sent = serve.sent.last().unwrap();
    assert!(
        sent.contains("改成蓝色") && !sent.contains("Tango 在等你选择"),
        "bare words: {sent}"
    );
    assert!(
        app.todos.is_empty(),
        "the queued answer settled the ask: {:?}",
        app.todos
    );
}

#[test]
fn queued_choice_answer_keeps_its_question_and_reference_card() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "要改吗？\n?choice\n1. 改\n   立即修改\n2. 不改".into();
    app.commit_stream();
    app.busy = true;
    type_str(&mut app, &mut serve, "改成蓝色");
    app.key(KeyCode::Enter.into(), &mut serve);
    assert!(
        app.local_queue[0].choice.is_some(),
        "choice rides through the queue"
    );
    app.busy = false;
    app.turn_over(&mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["text"], "改成蓝色");
    assert_eq!(sent["choiceQuestion"], "要改吗？");
    assert_eq!(sent["display"], "改成蓝色");
    assert!(
        app.lines
            .iter()
            .any(|l| l.tone == Tone::Muted && l.text.contains("立即修改")),
        "the reference card appears when the queued answer goes out"
    );
    assert!(app.todos.is_empty());
    assert_card_above_answer(&app);
}

#[test]
fn own_answer_line_shows_the_typing_and_the_input_box_stays_empty() {
    use ratatui::{
        Terminal,
        backend::{Backend, TestBackend},
    };
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "要改吗？\n?choice\n1. 改\n2. 不改".into();
    app.commit_stream();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let rows = |terminal: &mut Terminal<TestBackend>, app: &mut App| -> Vec<String> {
        terminal.draw(|f| app.draw(f)).unwrap();
        let buffer = terminal.backend().buffer();
        // wide chars leave a blank cell after them: compare without whitespace
        (0..24)
            .map(|y| {
                (0..80)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect::<String>()
            })
            .collect()
    };
    // empty: the line invites, as the panel's last content row, and the input box under
    // the panel keeps only its rule
    let screen = rows(&mut terminal, &mut app);
    assert!(
        screen
            .iter()
            .any(|r| r.contains("✎其他：直接写你的回答，enter发送")),
        "invitation missing: {screen:?}"
    );
    assert_eq!(
        app.input_area.height, 2,
        "no draft rows in the box while the panel is open: its bottom border only"
    );
    // the terminal cursor waits on the line, right after the pen
    let (ex, pen_row) = app.choice_rows.last().map(|(r, _)| (r.x, r.y + 1)).unwrap();
    assert_eq!(
        terminal.backend_mut().get_cursor_position().unwrap(),
        Position::new(ex + 2, pen_row)
    );
    // typing shows on the panel's line only
    type_str(&mut app, &mut serve, "改成蓝色");
    let screen = rows(&mut terminal, &mut app);
    let (ex, pen_row) = app.choice_rows.last().map(|(r, _)| (r.x, r.y + 1)).unwrap();
    assert!(
        screen[pen_row as usize].contains("✎改成蓝色"),
        "the answer shows on the line: {screen:?}"
    );
    assert_eq!(
        terminal.backend_mut().get_cursor_position().unwrap(),
        Position::new(ex + 2 + 8, pen_row)
    );
    // the box's rows under the panel's own-answer line (the row after its last clickable
    // one; what is left is the border): no draft
    let under = (app.choice_rows.last().unwrap().0.y + 2) as usize;
    let bottom = (app.input_area.y + app.input_area.height) as usize;
    assert!(under <= bottom, "{under} {bottom}");
    assert!(
        screen[under..bottom]
            .iter()
            .all(|r| !r.contains("改成蓝色")),
        "the input box shows no draft under the panel: {:?}",
        &screen[under..bottom]
    );
    // esc keeps its meaning for the words first: the draft clears (as anywhere else), the
    // panel stays for the next esc — and once it is aside the box is the typing surface again
    app.key(KeyCode::Esc.into(), &mut serve);
    assert!(
        typed(&app).is_empty(),
        "esc clears the draft as it does anywhere"
    );
    assert!(
        app.own_answer_focused(),
        "the panel itself waits for the next esc"
    );
    app.key(KeyCode::Esc.into(), &mut serve);
    assert!(
        !app.own_answer_focused(),
        "the second esc steps the panel aside"
    );
    let screen = rows(&mut terminal, &mut app);
    assert!(
        screen.iter().all(|r| !r.contains("✎其他")),
        "the line is gone with the panel: {screen:?}"
    );
    assert_eq!(
        app.input_area.height, 3,
        "the box holds a draft row and the border again"
    );
}

#[test]
fn own_answer_window_keeps_the_cursor_in_view() {
    let chars = |s: &str| s.chars().collect::<Vec<_>>();
    // fits: the whole row, the cursor where it is (the end counts)
    assert_eq!(
        App::own_answer_window(&chars("abcd"), 4, 10),
        ("abcd".to_string(), 4)
    );
    assert_eq!(
        App::own_answer_window(&chars("abcd"), 2, 10),
        ("abcd".to_string(), 2)
    );
    // too wide: a window around the cursor, "…" on every cut side
    assert_eq!(
        App::own_answer_window(&chars("abcdefgh"), 8, 5),
        ("…fgh".to_string(), 4)
    );
    assert_eq!(
        App::own_answer_window(&chars("abcdefgh"), 3, 5),
        ("…def…".to_string(), 1)
    );
    // wide chars take two columns each
    assert_eq!(
        App::own_answer_window(&chars("改成蓝色"), 4, 10),
        ("改成蓝色".to_string(), 8)
    );
    assert_eq!(
        App::own_answer_window(&chars("改成蓝色"), 4, 6),
        ("…蓝色".to_string(), 5)
    );
    // a pasted multi-row draft: only the cursor's row, "…" for the rest
    assert_eq!(
        App::own_answer_window(&chars("ab\ncd\nef"), 4, 10),
        ("…cd…".to_string(), 2)
    );
    assert_eq!(
        App::own_answer_window(&chars("ab\ncd"), 2, 10),
        ("ab…".to_string(), 2)
    );
    assert_eq!(
        App::own_answer_window(&chars("ab\ncd"), 6, 10),
        ("…cd".to_string(), 3)
    );
}

#[test]
fn chat_language_tells_scripts_apart() {
    assert_eq!(ChatLang::of("要改吗？"), Some(ChatLang::Zh));
    assert_eq!(ChatLang::of("Ship it now?"), Some(ChatLang::En));
    assert_eq!(ChatLang::of("今すぐ出しますか？"), Some(ChatLang::Ja));
    assert_eq!(ChatLang::of("바로 배포할까요?"), Some(ChatLang::Ko));
    assert_eq!(ChatLang::of("déploiement bientôt ?"), Some(ChatLang::En));
    assert_eq!(ChatLang::of("Czy wdrożyć?"), Some(ChatLang::En));
    assert_eq!(ChatLang::of("3"), None, "no letters to tell by");
    assert_eq!(ChatLang::of("❯ 2"), None);
    // the TUI's own lead-in does not pin the language: it is stripped first
    let mut app = App::new();
    app.push_user("Refactor the parser");
    app.push_user("About: Ship it now Tango is waiting for your choice: looks good");
    assert_eq!(app.chat_language(), ChatLang::En);
    let mut app = App::new();
    app.push_user("重构解析器");
    app.push_user("关于现在就发吗，Tango 在等你选择: 可以");
    assert_eq!(app.chat_language(), ChatLang::Zh);
}

#[test]
fn suggest_line_lands_in_todo_and_renders_clean() {
    let mut app = App::new();
    app.stream = "主体已完成。?suggest 之后顺手补个回归测试\n继续下一步。".into();
    app.commit_stream();
    assert!(app.choices.is_none(), "a suggestion is not a blocking ask");
    assert_eq!(app.todos.len(), 1);
    assert!(matches!(
        &app.todos[0].kind,
        TodoKind::Suggest { text } if text == "之后顺手补个回归测试"
    ));
    assert!(
        !app.lines.iter().any(|l| l.text.contains("?suggest")),
        "marker stripped from chat"
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("之后顺手补个回归测试")),
        "suggestion text still visible in context"
    );
}

#[test]
fn picking_choice_sends_prompt_and_clears_todo() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "要改吗？\n?choice\n1. 现在就改\n2. 不改".into();
    app.commit_stream();
    app.pick_choice(&mut serve, 0);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "prompt");
    assert_eq!(sent["text"], "现在就改");
    assert_eq!(
        sent["choiceQuestion"], "要改吗？",
        "the model-facing prompt carries the question its answer belongs to"
    );
    assert_eq!(
        sent["display"], "现在就改",
        "the session keeps the bare answer for replay"
    );
    assert!(app.choices.is_none(), "panel retires once answered");
    assert!(app.todos.is_empty(), "answered choice leaves the todo list");
}

#[test]
fn answered_choice_leaves_a_read_only_reference_card_live_and_on_resume() {
    let ask = "外部操作风险策略？\n?choice\n| Swarm 授权\n1. 内建安全基线\n   管理员可以收紧\n2. 完全由用户配置\n   容易漏掉关键保护规则\n3. 由 Runtime 判断\n   由任务决定";
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push_user("先看配置");
    app.stream = ask.into();
    app.commit_stream();
    app.pick_choice(&mut serve, 0);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["text"], "内建安全基线");
    assert_eq!(sent["choiceQuestion"], "外部操作风险策略？");
    assert_eq!(sent["display"], "内建安全基线");
    assert!(
        !sent.to_string().contains("完全由用户配置")
            && !sent.to_string().contains("容易漏掉关键保护规则"),
        "option list is display-only, never in the model payload: {sent}"
    );

    let mut resumed = App::new();
    resumed.load_history(&json!({"total": 2, "items": [
        {"kind": "assistant", "text": ask},
        {"kind": "user",
         "text": "The question I am answering: 外部操作风险策略？\nMy answer: 内建安全基线",
         "display": "内建安全基线"}
    ]}));
    for (label, a) in [("live", &mut app), ("resumed", &mut resumed)] {
        assert!(a.choices.is_none() && a.todos.is_empty(), "{label}");
        assert!(
            a.lines
                .iter()
                .filter(|l| l.tone == Tone::User)
                .all(|l| !l.text.contains("完全由用户配置")),
            "{label}: the card is reference rows, not another user prompt"
        );
        let rows: Vec<&str> = a.lines.iter().map(|l| l.text.as_str()).collect();
        for needle in [
            "问题：外部操作风险策略？",
            "Swarm 授权",
            "1. 内建安全基线",
            "管理员可以收紧",
            "2. 完全由用户配置",
            "容易漏掉关键保护规则",
            "3. 由 Runtime 判断",
            "由任务决定",
            "回答：内建安全基线",
        ] {
            assert!(
                rows.iter().any(|r| r.contains(needle)),
                "{label}: missing {needle:?} in {rows:?}"
            );
        }
        assert!(
            a.lines
                .iter()
                .any(|l| l.tone == Tone::Muted && l.text.contains("管理员可以收紧")),
            "{label}: the explanation keeps its muted tone"
        );
        assert!(
            a.lines
                .iter()
                .any(|l| l.tone == Tone::Success && l.text.contains("1. 内建安全基线")),
            "{label}: the picked option is marked"
        );
        assert_card_above_answer(a);
        let screen = input_screen(a, 110, 30)
            .join("\n")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>();
        for part in ["外部操作风险策略", "2.完全由用户配置", "由任务决定"] {
            assert!(
                screen.contains(part),
                "{label}: {part} not drawn:\n{screen}"
            );
        }
    }
}

#[test]
fn own_choice_answer_is_paired_and_referenced_too() {
    let ask = "要允许哪种访问？\n?choice\n1. 只读\n   不改文件\n2. 读写\n   可以修改";
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = ask.into();
    app.commit_stream();
    type_str(&mut app, &mut serve, "只允许查看日志");
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["text"], "只允许查看日志");
    assert_eq!(sent["choiceQuestion"], "要允许哪种访问？");
    assert_eq!(sent["display"], "只允许查看日志");
    assert!(!sent.to_string().contains("可以修改"));
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("回答：只允许查看日志")),
        "custom answers get the same reference card"
    );
    assert!(
        app.lines.iter().all(|l| !l.text.contains("✓")),
        "no option is marked chosen for a custom answer"
    );
    assert_card_above_answer(&app);
}

#[test]
fn typed_option_number_plus_enter_picks_it() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let enter = crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    app.stream = "要改吗？\n?choice\n1. 现在就改\n2. 不改\n3. 先不动".into();
    app.commit_stream();
    for ch in "3".chars() {
        app.key(
            crossterm::event::KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut serve,
        );
    }
    app.key(enter, &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(
        sent["text"], "先不动",
        "the option label goes out, not \"3\""
    );
    assert!(app.choices.is_none() && app.input.is_empty());

    // 4 = the built-in explain row; it asks for a walkthrough
    app.busy = false; // the turn the pick started has ended
    app.stream = "?choice\n1. a\n2. b\n3. c".into();
    app.commit_stream();
    app.input = "4".chars().collect();
    app.cursor = 1;
    app.key(enter, &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert!(sent["text"].as_str().unwrap().starts_with("请逐项详细解释"));

    // out of range, or more than a number: not a pick but the user's own answer — which
    // goes out as the bare words, even for a stand-in ask (no question before ?choice)
    for text in ["9", "3 个文件"] {
        app.busy = false;
        app.stream = "?choice\n1. a\n2. b".into();
        app.commit_stream();
        app.input = text.chars().collect();
        app.cursor = app.input.len();
        app.key(enter, &mut serve);
        let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        assert_eq!(sent["text"], text);
    }
}

#[test]
fn alt_arrows_hop_between_user_prompts() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    for (q, a) in [("第一问", "答一"), ("第二问", "答二"), ("第三问", "答三")] {
        app.push_user(q);
        for c in ["a", "b", "c"] {
            app.push(format!("{a}{c}"), Tone::Text);
        }
    }
    app.chat_inner_w = 40;
    let texts: Vec<String> = app.chat_lines().iter().map(|l| l.text.clone()).collect();
    let user_flags: Vec<bool> = app.tone_rows().iter().map(|t| *t == Tone::User).collect();
    let think_flags: Vec<bool> = app
        .tone_rows()
        .iter()
        .map(|t| *t == Tone::Thinking)
        .collect();
    app.chat_rows =
        wrap_chat_rows_mixed(&texts, 40, &user_flags, &think_flags, &[], app.user_bubble);
    // 12 rows: p1 g0, ans g1-3, p2 g4, ans g5-7, p3 g8, ans g9-11
    app.chat_area = Rect::new(0, 0, 40, 4);
    let alt_up = crossterm::event::KeyEvent::new(KeyCode::Up, KeyModifiers::ALT);
    let alt_down = crossterm::event::KeyEvent::new(KeyCode::Down, KeyModifiers::ALT);
    // from the bottom (showing prompt 3's block): hop back lands prompt 2
    // with its first row just under the header
    app.key(alt_up, &mut serve);
    assert_eq!(app.scroll_back, 5, "prompt 2 at the top of the view");
    // then prompt 1; a third press stays (oldest)
    app.key(alt_up, &mut serve);
    assert_eq!(app.scroll_back, 8);
    app.key(alt_up, &mut serve);
    assert_eq!(app.scroll_back, 8, "already the oldest prompt");
    // forward hops: prompt 2, prompt 3, then back to the bottom
    app.key(alt_down, &mut serve);
    assert_eq!(app.scroll_back, 5);
    app.key(alt_down, &mut serve);
    assert_eq!(app.scroll_back, 1);
    app.key(alt_down, &mut serve);
    assert_eq!(app.scroll_back, 0, "no prompt below → back to the bottom");
}

#[test]
fn resumed_old_think_tags_become_a_thinking_row_not_text() {
    let mut app = App::new();
    app.load_history(&json!({"total": 4, "items": [
        {"kind": "user", "text": "做"},
        {"kind": "assistant", "text": "现在开始\n<thinking>先看代码"},
        {"kind": "thinking", "text": "再想一下"},
        {"kind": "assistant", "text": "完成"}
    ]}));
    assert!(
        app.lines.iter().all(|l| !l.text.contains("<thinking>")),
        "the tag never shows as text: {:?}",
        app.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>()
    );
    let thinking: Vec<&ChatLine> = app
        .lines
        .iter()
        .filter(|l| l.tone == Tone::Thinking)
        .collect();
    assert_eq!(
        thinking.len(),
        2,
        "two thinking rows: {:?}",
        thinking.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    assert!(thinking.iter().any(|l| l.text.contains("先看代码")));
    assert!(thinking.iter().any(|l| l.text.contains("再想一下")));
    assert!(
        app.lines
            .iter()
            .any(|l| l.tone == Tone::Text && l.text.contains("现在开始"))
    );
    assert!(app.lines.iter().any(|l| l.text.contains("完成")));
}

#[test]
fn resumed_session_backfills_the_prompt_history_for_recall() {
    let mut app = App::new();
    app.load_history(&json!({"total": 3, "items": [
        {"kind": "user", "text": "第一问"},
        {"kind": "assistant", "text": "答"},
        {"kind": "user", "text": "再问"}
    ]}));
    assert_eq!(app.prompt_history, vec!["第一问", "再问"]);
    // ↑ recalls the newest, then the oldest — same as after a live session
    assert!(app.history_up());
    assert_eq!(app.input.iter().collect::<String>(), "再问");
    assert!(app.history_up());
    assert_eq!(app.input.iter().collect::<String>(), "第一问");
    // consecutive identical prompts dedupe like a live send
    let mut app = App::new();
    app.load_history(&json!({"total": 2, "items": [
        {"kind": "user", "text": "继续"},
        {"kind": "user", "text": "继续"}
    ]}));
    assert_eq!(app.prompt_history, vec!["继续"]);
}

#[test]
fn a_resumed_preset_prompt_replays_as_its_label() {
    let mut app = App::new();
    app.load_history(&json!({"total": 2, "items": [
            {"kind": "user", "text": "(Go ahead) Do what you proposed in your last reply. Start now, work through it, and report the result briefly, in the language the user writes in.", "display": "去做"},
            {"kind": "assistant", "text": "做完了"}
        ]}));
    assert!(
        app.lines
            .iter()
            .any(|l| l.tone == Tone::User && l.text.contains("去做")),
        "the label replays"
    );
    assert!(
        !app.lines
            .iter()
            .any(|l| l.tone == Tone::User && l.text.contains("in the language")),
        "not the whole preset: {:?}",
        app.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>()
    );
    // recall still recalls the prompt text itself
    assert_eq!(
        app.prompt_history.last().map(String::as_str),
        Some(
            "(Go ahead) Do what you proposed in your last reply. Start now, work through it, and report the result briefly, in the language the user writes in."
        )
    );
}

#[test]
fn resumed_history_only_revives_unanswered_choices_and_suggestions() {
    let mut app = App::new();
    let ask = |q: &str| json!({"kind": "assistant", "text": format!("{q}\n?choice\n1. a\n2. b\n?suggest idea {q}")});
    app.load_history(&json!({"total": 4, "items": [
            {"kind": "user", "text": "q1"}, ask("old"), {"kind": "user", "text": "a"}, {"kind": "assistant", "text": "ok"}
        ]}));
    assert!(
        app.choices.is_none(),
        "an answered choice doesn't reopen on resume"
    );
    assert!(
        app.todos.is_empty(),
        "answered choice / old suggestion stay out of todo"
    );

    let mut app = App::new();
    app.load_history(&json!({"total": 4, "items": [
        {"kind": "user", "text": "q1"}, ask("old"), {"kind": "user", "text": "a"}, ask("new")
    ]}));
    assert_eq!(
        app.choices.as_ref().map(|c| c.question.as_str()),
        Some("new")
    );
    assert_eq!(
        app.todos.len(),
        2,
        "the trailing, unanswered choice and suggestion survive"
    );
}

#[test]
fn unrelated_submit_hides_panel_keeps_todo() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "要现在就改吗？\n?choice\n1. 现在就改\n2. 不改".into();
    app.commit_stream();
    app.submit_text(&mut serve, "先做另一件事".into(), vec![]);
    assert!(app.choices.is_none(), "panel steps aside for a new prompt");
    assert_eq!(
        app.todos.len(),
        1,
        "unanswered choice stays in todo until explicitly handled"
    );
}

/// 「要不要我顺手把权重预先下载好？」 is the model offering, not asking. A to-do row reads as
/// work the user owes, so these offers never reach the list — the reply still shows them.
#[test]
fn an_offer_to_do_something_extra_is_not_parked_as_a_todo() {
    let cases = [
        // the shape from the reported screenshots
        "要不要我顺手把 DINOv3 的权重也预先下载好，避免首次真实使用时再等一次？",
        "需要我现在就把这段改成只读吗？",
        "需不需要我补一个回归测试？",
        "**要不要**我顺便把快照也清一下？",
        "- 要不要我先跑一遍测试？",
        "Shall I also pre-download the weights?",
        "Do you want me to add a regression test for this?",
    ];
    for ask in cases {
        let mut app = App::new();
        let mut serve = Serve::mock();
        app.stream = ask.to_string();
        app.commit_stream();
        assert!(app.todos.is_empty(), "an offer was parked: {ask}");
        // skipping the row must not swallow the sentence: it is still there to read,
        // minus the markdown emphasis the renderer strips
        let needle: String = ask
            .chars()
            .filter(|c| *c != '*' && *c != '`' && *c != '_')
            .collect();
        let needle = needle
            .trim_start_matches("- ")
            .trim_start_matches("* ")
            .to_string();
        assert!(
            app.lines.iter().any(|l| l.text.contains(&needle)),
            "the reply itself must stay visible: {ask} / lines: {:?}",
            app.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>()
        );
    }
}

/// A question — even one the model genuinely needs answered — is not a to-do. It waits on the
/// user, and a row in that panel reads as owed work that no action can complete.
#[test]
fn a_plain_question_is_not_recorded() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "这台机器上的权重目录是哪个？".into();
    app.commit_stream();
    assert!(app.todos.is_empty(), "a question never becomes a row");
    assert!(
        app.lines.iter().any(|l| l.text.contains("权重目录")),
        "but it is still readable in the chat"
    );
    assert!(
        !app.status_segments_text().contains("❓"),
        "no badge from a question"
    );
}

/// The classifier is narrow on purpose: a sentence about what the WORK requires is not an
/// offer by the model, so it must not be swallowed by the same words.
#[test]
fn an_offer_is_told_apart_from_a_question_about_the_work() {
    assert!(is_offer_to_act("要不要我顺手把权重也下载好？"));
    assert!(is_offer_to_act("Shall I pre-download it?"));
    assert!(is_offer_to_act("**需不需要我**加个开关？"));
    // about the task, not an offer to act on the user's behalf
    assert!(!is_offer_to_act("这个字段要必填吗？"));
    assert!(!is_offer_to_act("所以要把这个修掉吗？"));
    assert!(!is_offer_to_act(
        "缓存命中率低是因为前缀变了还是渠道不缓存？"
    ));
    assert!(!is_offer_to_act("Which tokenizer does this model use?"));
    assert!(!is_offer_to_act(""));
}

/// The list holds explicit items only. A reply ending on a bare question mark records
/// nothing; what the model marks itself (`?choice`, `?suggest`) and what the user wrote
/// (`/todo <text>`) still land, and still need to be handled one by one.
/// A `?choice` with no question of its own still arms the panel (the standing label titles
/// it, which is fine for something on screen right now), but it records **no** to-do row: a
/// row reading 「Tango 在等你选择」 describes the interface, and nobody can do that.

/// `/todo clear` is destructive and touches the saved file, so it takes two sends. The armed
/// state is the row count: a list that changed in between re-arms rather than clearing on the
/// strength of a notice about a different list.
#[test]
fn todo_clear_needs_two_sends_and_clears_the_file_too() {
    let dir = std::env::temp_dir().join(format!("tango-todo-clear-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.notes_home = Some(dir.clone());
    app.run_slash("/todo 修登录 bug", &mut serve);
    app.run_slash("/todo 补回归测试", &mut serve);
    app.todos.push(TodoItem {
        kind: TodoKind::Suggest {
            text: "改用连接池".into(),
        },
    });
    assert_eq!(app.todos.len(), 3);

    // first send: nothing is cleared, the notice names what would go
    app.run_slash("/todo clear", &mut serve);
    assert_eq!(app.todos.len(), 3, "the first send only arms");
    assert_eq!(app.todo_clear_armed, 3);
    let said = app
        .lines
        .iter()
        .map(|l| l.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        said.contains("再发一次"),
        "the notice asks to confirm: {said}"
    );
    assert!(
        said.contains("2 条你自己的笔记"),
        "it counts the notes: {said}"
    );
    let saved = std::fs::read_to_string(app.notes_file().unwrap()).unwrap();
    assert!(
        saved.contains("修登录 bug"),
        "the file is untouched while only armed"
    );

    // second send: everything goes, notes and all
    app.run_slash("/todo clear", &mut serve);
    assert!(app.todos.is_empty(), "the second send clears");
    assert_eq!(app.todo_clear_armed, 0, "and disarms");
    assert!(
        !app.todo_manage,
        "the manager closes with nothing left to show"
    );
    let saved = std::fs::read_to_string(app.notes_file().unwrap());
    // an empty note set may drop the file's key entirely, so "no file" is also cleared
    let gone = match &saved {
        Ok(s) => !s.contains("修登录 bug") && !s.contains("补回归测试"),
        Err(_) => true,
    };
    assert!(gone, "the saved notes are cleared too: {saved:?}");

    // an empty list is said, not armed
    let mut app2 = App::new();
    app2.run_slash("/todo clear", &mut Serve::mock());
    assert_eq!(app2.todo_clear_armed, 0);
    assert!(app2.lines.iter().any(|l| l.text.contains("已经是空的")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The count-based arm: if the list changed after the warning, the second send does not fire.
#[test]
fn todo_clear_rearms_when_the_list_changed_after_the_warning() {
    let dir = std::env::temp_dir().join(format!("tango-todo-rearm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.notes_home = Some(dir.clone());
    for text in ["甲", "乙", "丙"] {
        app.run_slash(&format!("/todo {text}"), &mut serve);
    }
    app.run_slash("/todo clear", &mut serve);
    assert_eq!(app.todo_clear_armed, 3);
    // the list changed underneath (a row was completed elsewhere): the old confirmation is void
    app.todos.remove(0);
    app.run_slash("/todo clear", &mut serve);
    assert_eq!(
        app.todos.len(),
        2,
        "it re-armed instead of clearing on stale consent"
    );
    assert_eq!(app.todo_clear_armed, 2);
    // and now it goes
    app.run_slash("/todo clear", &mut serve);
    assert!(app.todos.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// esc cancels the armed clear, the same rule as /editlast.
#[test]
fn todo_clear_arm_is_cancelled_by_esc() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.todos.push(TodoItem::note("一条笔记"));
    app.run_slash("/todo clear", &mut serve);
    assert_eq!(app.todo_clear_armed, 1);
    app.key(
        crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ),
        &mut serve,
    );
    assert_eq!(
        app.todo_clear_armed, 0,
        "esc backs out of the armed confirm"
    );
    app.run_slash("/todo clear", &mut serve);
    assert_eq!(
        app.todos.len(),
        1,
        "so the next send is a fresh warning, not a clear"
    );
}

/// `/restart now` is the one-keystroke form of "esc, then /restart": it interrupts the running
/// round and asks for the restart in the same breath. Plain `/restart` still refuses mid-turn.
#[test]
fn restart_now_cancels_the_round_and_restarts() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.session_full = "1d587483-0000-0000-0000-000000000000".into();
    app.session_holds_content = true;
    app.busy = true;

    // plain /restart: refused, nothing asked
    app.run_slash("/restart", &mut serve);
    assert!(app.restart.is_none(), "plain /restart waits for the turn");
    assert!(!app.quit);

    // /restart now: an interrupt goes out and the restart is requested
    app.run_slash("/restart now", &mut serve);
    let sent = serve.sent.join("\n");
    assert!(
        sent.contains("\"cmd\":\"interrupt\""),
        "the round is cancelled: {sent}"
    );
    assert!(app.restart.is_some(), "and the restart is queued");
    assert!(
        app.quit,
        "which ends this process so a new binary takes over"
    );
    assert_eq!(
        app.restart.as_ref().unwrap().resume.as_deref(),
        Some("1d587483-0000-0000-0000-000000000000"),
        "still the same session"
    );
    let said = app
        .lines
        .iter()
        .map(|l| l.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(said.contains("已取消当前回合"), "and it says so: {said}");
}

/// Idle, `now` is just accepted — no interrupt needed, no double meaning.
#[test]
fn restart_now_while_idle_restarts_without_an_interrupt() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.session_full = "1d587483-0000-0000-0000-000000000000".into();
    app.prompt_sent = true;
    app.run_slash("/restart NOW", &mut serve);
    assert!(app.restart.is_some(), "case-insensitive");
    assert!(
        !serve.sent.iter().any(|s| s.contains("interrupt")),
        "nothing to cancel"
    );
}

/// Neither form restarts before serve is up: there would be no session to continue.
#[test]
fn restart_without_a_session_says_so() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.run_slash("/restart now", &mut serve);
    assert!(app.restart.is_none(), "no session, no restart");
}

#[test]
fn a_choice_ask_without_a_question_arms_the_panel_but_adds_no_todo() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // the bare form: the marker is the first thing in the reply
    app.stream = "?choice\n1. 走 A 方案\n2. 走 B 方案".into();
    app.commit_stream();
    assert!(
        app.choices.is_some(),
        "the panel still arms, so the ask is answerable now"
    );
    assert!(app.todos.is_empty(), "but the filler is not a to-do");
    assert!(
        !app.status_segments_text().contains("❓"),
        "no badge from a row that was never added"
    );
    // and it does not arrive later either: the panel is transient, the list is not
    app.submit_text(&mut serve, "先不动".into(), vec![]);
    assert!(app.todos.is_empty());
}

/// The same block **with** its question is a real ask — naming a decision the user owes — so
/// it parks and stays findable, exactly as before.
#[test]
fn a_choice_ask_with_a_question_still_parks() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "这两个权重目录要合并成一个吗？\n?choice\n1. 合并\n2. 保持分开".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 1, "a named ask is worth finding again");
    assert!(app.status_segments_text().contains("❓"));
    let parked = match &app.todos[0].kind {
        TodoKind::Choice { question, .. } => question.clone(),
        other => panic!("expected a choice row, got {other:?}"),
    };
    assert!(
        parked.contains("合并成一个"),
        "the row carries the real question: {parked}"
    );
}

#[test]
fn only_explicit_items_reach_the_list() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "所以要把这个修掉吗？".into();
    app.commit_stream();
    assert!(app.choices.is_none(), "a plain question is not a ?choice");
    assert!(app.todos.is_empty(), "and it is not a to-do either");

    // an explicit choice parks and survives an unrelated prompt
    app.stream = "要按这个方案改吗？\n?choice\n1. 改\n2. 不改".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 1);
    assert!(
        app.status_segments_text().contains("❓"),
        "badge via the explicit row"
    );
    // an explicit suggestion parks too
    app.stream = "另外 ?suggest 补个测试".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 2);
    // and a new prompt answers the on-screen panel without clearing the list
    app.submit_text(&mut serve, "别的事".into(), vec![]);
    assert_eq!(
        app.todos.len(),
        2,
        "explicit items need per-item handling, not any prompt"
    );
}

/// The shape rule applies to the model's own blocks too: `?todos` says *record this*, and a
/// recorded question or offer is the wrong thing under this rule. Skipped lines are counted out
/// loud, so nothing vanishes without a trace.
#[test]
fn a_todos_block_records_tasks_and_skips_questions_and_offers() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "?todos\n- 预下载 DINOv3 权重\n- 是否需要把 ltx-2 也预先拉一遍？\n- 要不要我顺手清掉旧快照？\n- 补冷启动回归测试\n".into();
    app.commit_stream();
    let kept: Vec<String> = app
        .todos
        .iter()
        .filter_map(|x| match &x.kind {
            TodoKind::Suggest { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        kept,
        vec!["预下载 DINOv3 权重", "补冷启动回归测试"],
        "only the two real tasks: {kept:?}"
    );
    let lines = app
        .lines
        .iter()
        .map(|l| l.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(lines.contains("已记入待办 2 项"), "{lines}");
    assert!(
        lines.contains("2 条是提问或提议"),
        "the skip is announced: {lines}"
    );
}

/// A `?suggest` phrased as a question is shown but not parked.
#[test]
fn a_question_shaped_suggestion_is_not_parked() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "?suggest 是否应该把权重目录改到外置盘？".into();
    app.commit_stream();
    assert!(
        app.todos.is_empty(),
        "the question shape wins over the marker"
    );
    assert!(
        app.lines.iter().any(|l| l.text.contains("未记入待办")),
        "and the reason is said"
    );
    // a real suggestion still records
    app.stream = "?suggest 把权重目录改到外置盘".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 1);
}

/// The shape classifier: what counts as a task.
#[test]
fn a_task_is_an_action_not_a_question() {
    for ask in [
        "要不要我顺手把权重也下载好？",
        "是否需要加一层缓存？",
        "Is the token cache shared?",
        "能不能先跑一遍测试？",
        "**要不要**我清掉旧快照？",
        "- 需不需要补测试？",
    ] {
        assert!(is_not_a_task(ask), "read as a task, but is not: {ask}");
    }
    for task in [
        "预下载 DINOv3 权重",
        "把权重目录改到外置盘",
        "补冷启动回归测试",
        "Fix the tokenizer path",
        "这个字段要必填吗，先按必填处理",
    ] {
        assert!(!is_not_a_task(task), "a real task was skipped: {task}");
    }
    assert!(!is_not_a_task(""));
}

#[test]
fn status_shows_pending_badge() {
    let mut app = App::new();
    app.todos.push(TodoItem {
        kind: TodoKind::Suggest { text: "x".into() },
    });
    assert!(app.status_segments_text().contains("❓"));
}

#[test]
fn display_width_matches_the_renderer() {
    // ratatui lays text out with unicode-width; the mapping must agree or
    // clicks/selection drift right on lines carrying emoji
    assert_eq!(display_width("❓"), 2);
    assert_eq!(display_width("💡"), 2);
    assert_eq!(display_width("✅"), 2);
    assert_eq!(display_width("🔧"), 2);
    // ambiguous-width symbols stay 1 in the renderer — must stay 1 here too
    assert_eq!(display_width("⚙"), 1);
    assert_eq!(display_width("❯"), 1);
    assert_eq!(display_width("中"), 2);
    assert_eq!(display_width("a"), 1);
}

#[test]
fn emoji_columns_map_to_exact_chars() {
    let mut app = App::new();
    app.chat_inner_w = 40;
    app.chat_scroll_offset = 0;
    app.chat_rows = wrap_chat_rows(&["💡 已完成，继续".to_string()], 40);
    // screen cols: 💡=0-1, space=2, 已=3-4, 完=5-6
    assert_eq!(app.chat_line_hit(0, 3, 0).map(|(_, _, i)| i), Some(2));
    assert_eq!(app.chat_line_hit(0, 4, 0).map(|(_, _, i)| i), Some(2));
    assert_eq!(app.chat_line_hit(0, 5, 0).map(|(_, _, i)| i), Some(3));
}

#[test]
fn idle_rule_labels_commit_and_push_click_to_act() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.git_dirty = true;
    app.git_ahead = true;
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let y = app.input_area.y;
    let row: String = (0..80)
        .map(|x| t.backend().buffer()[(x, y)].symbol())
        .collect();
    assert!(
        row.contains('动') || row.contains("actions"),
        "rule row: {row}"
    );
    assert!(
        row.starts_with('╭') && (row.contains("idle") || row.contains('空')),
        "work text stays left: {row}"
    );
    // one actions button plus the always-on 下一步
    assert!(
        row.contains('下') || row.contains("next"),
        "rule row: {row}"
    );
    assert_eq!(
        app.rule_label_areas.len(),
        2,
        "actions and next hit-testable"
    );
    let (first, actions_r) = app.rule_label_areas[0];
    assert_eq!(first, RuleLabel::Actions);
    let (second, next_r) = app.rule_label_areas[1];
    assert_eq!(second, RuleLabel::Next);
    // clean tree → only 下一步 stays
    app.git_dirty = false;
    app.git_ahead = false;
    t.draw(|f| app.draw(f)).unwrap();
    assert_eq!(app.rule_label_areas.len(), 1);
    app.git_dirty = true;
    app.git_ahead = true;
    t.draw(|f| app.draw(f)).unwrap();
    // click commit: the model summarizes — a prompt turn goes out, the draft stays put
    let down = |app: &mut App, serve: &mut Serve, r: Rect| {
        app.handle(
            Event::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: r.x,
                row: r.y,
                modifiers: KeyModifiers::NONE,
            }),
            serve,
        );
    };
    // click actions: the list opens, nothing goes out yet
    down(&mut app, &mut serve, actions_r);
    let p = app.picker.as_ref().expect("actions picker");
    assert_eq!(p.kind, PickerKind::IdleActions);
    let ids: Vec<&str> = p.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "commit",
            "push",
            "commit-push",
            "commit-push-test",
            "test",
            "review",
            "pr"
        ]
    );
    // pick commit: the preset prompt goes out, the draft stays put
    app.input = "草稿还在".chars().collect();
    app.cursor = app.input.len();
    app.picker.as_mut().unwrap().sel = 0;
    app.accept_picker(&mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "prompt");
    assert_eq!(
        sent["text"], COMMIT_PROMPT,
        "the commit turn is the preset prompt"
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.tone == Tone::User && l.text.contains("/commit")),
        "the bubble shows the short label"
    );
    assert_eq!(
        app.input.iter().collect::<String>(),
        "草稿还在",
        "the draft is untouched"
    );
    app.input.clear();
    app.cursor = 0;
    app.busy = false;
    // pick push: the command goes out at once
    down(&mut app, &mut serve, actions_r);
    app.picker.as_mut().unwrap().sel = 1;
    app.accept_picker(&mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "git_push");
    // the acceptance action sends its own preset
    app.busy = false;
    down(&mut app, &mut serve, actions_r);
    app.picker.as_mut().unwrap().sel = 3;
    app.accept_picker(&mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["text"], COMMIT_PUSH_TEST_PROMPT);
    app.busy = false;
    // click 下一步: the panel opens in the choices panel, no command goes out
    let sent_before = serve.sent.len();
    down(&mut app, &mut serve, next_r);
    assert_eq!(serve.sent.len(), sent_before, "the panel only opens");
    let c = app.choices.as_ref().expect("the panel opened");
    assert!(c.quick, "it is the 下一步 panel");
    let labels: Vec<&str> = c.options.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "下一步",
            "下个待办",
            "去做",
            "做完为止",
            "重试",
            "先讲计划",
            "先讨论"
        ]
    );
    assert_eq!(c.sel, 0, "what's next preselected");
    t.draw(|f| app.draw(f)).unwrap();
    // one place for every such panel: inside the input box, on the rows right under its
    // rule, starting where the draft's own text starts
    assert_eq!(
        app.choice_rows[0].0.x, INPUT_X,
        "{:?}",
        app.choice_rows[0].0
    );
    assert!(app.modal_rect.is_none(), "not a modal");
    // an open ?choice / predictions panel is replaced — never two panels
    app.frame(
        json!({"type": "predict", "options": ["looks good"]}),
        &mut serve,
    );
    assert!(
        app.choices.as_ref().unwrap().quick,
        "a guess does not replace what the user opened"
    );
    assert_eq!(
        app.choices.as_ref().unwrap().options.len(),
        8,
        "it joins as a row instead"
    );
    t.draw(|f| app.draw(f)).unwrap();
    // while the panel is open the rule is the panel's: its title and its keys, none of
    // the idle labels
    assert!(
        app.rule_label_areas.is_empty(),
        "{:?}",
        app.rule_label_areas
    );
    // picking 去做 (index 2) sends that preset prompt as its own turn
    app.choices.as_mut().unwrap().sel = 2;
    app.pick_choice(&mut serve, 2);
    assert!(app.choices.is_none(), "panel closed");
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "prompt");
    assert_eq!(
        sent["text"], GO_AHEAD_PROMPT,
        "the model gets the full preset"
    );
    // the chat row shows the short label, not the whole English prompt
    assert!(
        app.lines
            .iter()
            .any(|l| l.tone == Tone::User && l.text.contains("去做")),
        "the bubble reads as the picked reply: {:?}",
        app.lines.last().map(|l| l.text.clone())
    );
    assert!(
        !app.lines
            .iter()
            .any(|l| l.tone == Tone::User && l.text.contains("in the language the user writes in")),
        "not the whole preset"
    );
    // hover moves the pointer and highlight to the row under the mouse; a click picks it
    app.busy = false; // idle again, so the click submits instead of queueing
    // the label's hit rect is registered by a draw made while no panel is open
    t.draw(|f| app.draw(f)).unwrap();
    assert_eq!(
        app.rule_label_areas.len(),
        2,
        "the idle labels are back: {:?}",
        app.rule_label_areas
    );
    // read again: the box moved since the first read (a draft is in it now)
    let (_, next_r) = app.rule_label_areas[1];
    down(&mut app, &mut serve, next_r);
    t.draw(|f| app.draw(f)).unwrap();
    // (no label rect to refresh: with the panel open the rule is the panel's; `next_r`
    // is where the label is again once the panel has closed)
    assert_eq!(app.choices.as_ref().unwrap().sel, 0);
    let (row, idx) = app
        .choice_rows
        .iter()
        .find(|(_, i)| *i == 3)
        .copied()
        .expect("the finish row");
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Moved,
        row.x + 2,
        row.y,
    );
    assert_eq!(
        app.choices.as_ref().unwrap().sel,
        3,
        "hover selects the row under the mouse"
    );
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        row.x + 2,
        row.y,
    );
    assert!(app.choices.is_none(), "the click picked");
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        sent["text"], KEEP_GOING_PROMPT,
        "the hovered row (做完为止) went out"
    );
    // esc hides the panel; the 下一步 label brings it back (the box is a row lower again
    // now that no panel is open: read the label's place from a fresh frame)
    app.busy = false;
    t.draw(|f| app.draw(f)).unwrap();
    let (_, next_r) = app.rule_label_areas[1];
    down(&mut app, &mut serve, next_r);
    app.key(KeyCode::Esc.into(), &mut serve);
    assert!(app.choices_collapsed, "esc hides it");
    // /next stays the direct keyboard path to what's next (idle: it goes out at once)
    app.busy = false;
    app.run_slash("/next", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["text"], NEXT_PROMPT);
    // while a turn runs it queues like any prompt
    app.busy = true;
    app.run_slash("/next", &mut serve);
    let queued = app.local_queue.last().unwrap().text.clone();
    assert_eq!(queued, NEXT_PROMPT);
}
