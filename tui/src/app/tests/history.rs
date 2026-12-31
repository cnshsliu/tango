use super::*;

#[test]
fn subagent_command_sends() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // the old name is not offered by completion but still works, same protocol command
    app.input = "/sub".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    let offered = app
        .popup
        .as_ref()
        .map(|p| p.items.clone())
        .unwrap_or_default();
    assert!(!offered.iter().any(|i| i == "/subtask"), "{offered:?}");
    app.input.clear();
    app.cursor = 0;
    app.popup = None;
    app.run_slash("/subtask 旧名", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "subtask");
    assert_eq!(sent["prompt"], "旧名");
    serve.sent.clear();
    app.run_slash("/subagent 修个测试", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "subtask");
    assert_eq!(sent["prompt"], "修个测试");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
                "data": {"task": {"id": "s1", "status": "running", "worktreeName": "bg-1"}}}),
        &mut serve,
    );
    assert!(app.lines.iter().any(|l| l.text.contains("s1")));
    let tone_of = |app: &App, needle: &str| {
        app.lines
            .iter()
            .find(|l| l.text.contains(needle))
            .map(|l| l.tone)
    };
    assert_eq!(tone_of(&app, "已派出"), Some(Tone::Subagent));
    // the write-back notice gets the subagent color; other notices stay muted
    app.frame(
        json!({"type": "notice", "text": "⑂ subagent bg-1 完成：3+2=5"}),
        &mut serve,
    );
    app.frame(
        json!({"type": "notice", "text": "other status"}),
        &mut serve,
    );
    assert_eq!(tone_of(&app, "3+2=5"), Some(Tone::Subagent));
    assert_eq!(tone_of(&app, "other status"), Some(Tone::Muted));
    // …and keeps it after /resume, while the main agent's replies stay plain text
    let mut app = App::new();
    app.load_history(&json!({"total": 3, "items": [
        {"kind": "user", "text": "问"},
        {"kind": "assistant", "text": "⑂ subagent bg-1 完成：3+2=5"},
        {"kind": "assistant", "text": "主代理回答"}
    ]}));
    assert_eq!(tone_of(&app, "3+2=5"), Some(Tone::Subagent));
    assert_ne!(tone_of(&app, "主代理回答"), Some(Tone::Subagent));
}

#[test]
fn mcp_command_lists_servers() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/mcp", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "mcp_list");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
                "data": {"servers": [{"name": "demo", "connected": true}]}}),
        &mut serve,
    );
    let v = app.viewer.as_ref().unwrap();
    assert!(v.text.contains("demo"));
    assert!(v.text.contains("已连接"));
}

#[test]
fn mcp_list_shows_addresses_errors_and_the_catalog() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/mcp", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    app.frame(
            json!({"type": "result", "id": sent["id"], "ok": true, "data": {
                "servers": [
                    {"name": "demo", "connected": true, "target": "node x.mjs --stdio"},
                    {"name": "github", "connected": false, "target": "https://api.githubcopilot.com/mcp/", "error": "POST …: HTTP 401 missing required Authorization header"}
                ],
                "catalog": [
                    {"id": "github", "description": "Repos, issues, pull requests", "auth": "a GitHub PAT in the environment: export GITHUB_PAT=…"},
                    {"id": "context7", "description": "Library docs", "auth": "none"}
                ]
            }}),
            &mut serve,
        );
    let v = app.viewer.as_ref().unwrap();
    assert!(
        v.text.contains("https://api.githubcopilot.com/mcp/"),
        "remote servers show their URL"
    );
    assert!(v.text.contains("HTTP 401"), "and why they did not connect");
    assert!(v.text.contains("/mcp add context7") && v.text.contains("Library docs"));
    assert!(
        v.text.contains("需要：a GitHub PAT"),
        "what the user must provide"
    );
    assert!(v.text.contains("✓ 已添加"), "the configured one is marked");
    assert!(
        !v.text.contains("/mcp add github\n  "),
        "…but still listed under its add line"
    );
}

#[test]
fn mcp_add_sends_the_name_and_tells_what_is_left() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let chat_text = |a: &App| {
        a.lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };
    app.run_slash("/mcp add context7", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["name"].as_str()),
        (Some("mcp_add"), Some("context7"))
    );
    app.frame(json!({"type": "result", "id": sent["id"], "ok": true, "data": {"added": "context7", "auth": "none"}}), &mut serve);
    assert!(chat_text(&app).contains("已添加 MCP context7"));
    assert!(chat_text(&app).contains("/restart"));
    app.run_slash("/mcp add github", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    app.frame(json!({"type": "result", "id": sent["id"], "ok": true, "data": {"added": "github", "auth": "a GitHub PAT in the environment: export GITHUB_PAT=…"}}), &mut serve);
    assert!(chat_text(&app).contains("还需要：a GitHub PAT"));
    // bare "add" and an unknown name don't blow up
    app.run_slash("/mcp add", &mut serve);
    assert!(chat_text(&app).contains("用法：/mcp add"));
    app.run_slash("/mcp add nope", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    app.frame(json!({"type": "result", "id": sent["id"], "ok": false, "error": "mcp_add: not in the catalog (context7, deepwiki, github, sentry)"}), &mut serve);
    assert!(chat_text(&app).contains("not in the catalog"));
}

#[test]
fn plugins_command_lists() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/plugins", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "plugins_list");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
                "data": {"plugins": [{"name": "demo", "description": "测试", "enabled": true}]}}),
        &mut serve,
    );
    assert!(app.viewer.as_ref().unwrap().text.contains("demo"));
}

#[test]
fn notice_frames_render_as_chat_lines() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type": "notice", "text": "⚠ 另一个会话正在此目录运行"}),
        &mut serve,
    );
    assert!(app.lines.iter().any(|l| l.text.contains("另一个会话")));
}

#[test]
fn copy_confirmation_is_a_toast_not_a_chat_line_and_expires() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let before = app.lines.len();
    app.toast("已复制 66 个字符到剪贴板");
    assert_eq!(app.lines.len(), before, "nothing lands in the chat");
    let mut term = Terminal::new(TestBackend::new(60, 20)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    // wide chars occupy two cells (the second is blank): compare the symbols without spaces
    let row = |term: &Terminal<TestBackend>, y: u16| -> String {
        (0..60)
            .map(|x| term.backend().buffer()[(x, y)].symbol().to_string())
            .collect()
    };
    let center: String = row(&term, 10);
    assert!(
        center.replace(' ', "").contains("✓已复制66个字符到剪贴板"),
        "centered vertically and horizontally: {center:?}"
    );
    let x = center.chars().take_while(|c| *c == ' ').count();
    let raw = " ✓ 已复制66个字符到剪贴板 ";
    let w = display_width(raw);
    assert_eq!(x, (60 - w) / 2, "screen-centred, not right-aligned: {center:?}");
    assert!(!row(&term, 0).contains("已复制"), "not in the top-right corner");
    // expired: gone on the next draw
    app.toast = Some((
        "old".into(),
        std::time::Instant::now() - std::time::Duration::from_millis(TOAST_MS as u64 + 10),
    ));
    term.draw(|f| app.draw(f)).unwrap();
    assert!(app.lines.iter().all(|l| !l.text.contains("old")) && app.toast.is_none());
    assert!(!row(&term, 10).contains("old"));
}

#[test]
fn a_long_toast_is_clipped_inside_a_narrow_terminal() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    app.toast("这是一条非常长的复制提示，用于验证窄终端不会越界绘制");
    let mut term = Terminal::new(TestBackend::new(20, 8)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let row: String = (0..20)
        .map(|x| term.backend().buffer()[(x, 4)].symbol().to_string())
        .collect();
    assert!(
        row.trim_start().starts_with('✓') && row.trim_end().ends_with('…'),
        "clipped toast stays within the narrow screen: {row:?}"
    );
}

#[test]
fn enter_runs_the_highlighted_command_of_the_completion() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let key = |app: &mut App, serve: &mut Serve, c: KeyCode| app.key(c.into(), serve);
    // "/mo" matches /model, /mode and /mouse; Enter runs the first, as typed in full
    app.input = "/mo".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    let p = app.popup.as_ref().unwrap();
    assert!(p.kind == PopKind::Slash);
    assert_eq!(p.sel, 0);
    assert_eq!(p.items[0].split(' ').next(), Some("/model"));
    key(&mut app, &mut serve, KeyCode::Enter);
    assert!(app.popup.is_none(), "the menu closes");
    assert!(app.input.is_empty(), "and the partial word went with it");
    assert!(
        serve.sent.iter().any(|l| l.contains("\"models\"")),
        "/model asked serve for the model list: {:?}",
        serve.sent
    );
    assert!(
        !serve.sent.iter().any(|l| l.contains("\"prompt\"")),
        "nothing was sent as a prompt"
    );
    assert!(
        !app.lines.iter().any(|l| l.text.contains("unknown command")),
        "/mo never ran as typed"
    );

    // ↓ first: Enter runs that row instead (bare /mode opens the mode picker)
    app.input = "/mo".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    key(&mut app, &mut serve, KeyCode::Down);
    assert_eq!(app.popup.as_ref().unwrap().sel, 1);
    assert_eq!(
        app.popup.as_ref().unwrap().items[1].split(' ').next(),
        Some("/mode")
    );
    key(&mut app, &mut serve, KeyCode::Enter);
    assert!(
        app.picker
            .as_ref()
            .is_some_and(|p| p.kind == PickerKind::Mode),
        "the second row ran"
    );
    assert!(app.popup.is_none() && app.input.is_empty());

    // Tab still only completes: the input holds the whole word, nothing runs yet
    app.picker = None;
    app.input = "/mo".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    key(&mut app, &mut serve, KeyCode::Tab);
    assert_eq!(app.input.iter().collect::<String>(), "/model ");
    assert!(app.popup.is_none());

    // an exact command runs as typed: the menu is not even open then
    app.clear_input();
    app.input = "/help".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    assert!(app.popup.is_none());
    key(&mut app, &mut serve, KeyCode::Enter);
    assert!(
        app.lines.iter().any(|l| l.text.contains("/model")),
        "/help printed the command list"
    );

    // Esc still only closes
    app.input = "/mo".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    key(&mut app, &mut serve, KeyCode::Esc);
    assert!(app.popup.is_none());
    assert_eq!(
        app.input.iter().collect::<String>(),
        "/mo",
        "the partial word stays to be edited"
    );
}

/// `/model ` offers `fast` and `smart` before `config.json` defines them, says which are
/// not set up yet, and still sends the choice: serve answers with how to configure it.
#[test]
fn an_offered_group_that_is_not_configured_is_listed_with_a_note() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let key = |app: &mut App, serve: &mut Serve, c: KeyCode| app.key(c.into(), serve);
    app.arg_groups = vec!["fast".into(), "smart".into()];
    app.arg_groups_missing = vec!["smart".into()];
    app.arg_models = vec!["ruaara/gemini-3.5-flash-lite".into()];
    app.input = "/model ".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    let p = app
        .popup
        .as_ref()
        .expect("the menu is open: both groups and the model are listed");
    assert_eq!(p.items.len(), 3, "{:?}", p.items);
    let at = p
        .items
        .iter()
        .position(|i| i == "smart")
        .expect("smart is offered");
    let said = |s: &str| p.descs[at].contains(s);
    assert!(
        said("尚未配置") || said("not set up"),
        "the note says it is not set up: {:?}",
        p.descs
    );
    let fast = p
        .items
        .iter()
        .position(|i| i == "fast")
        .expect("fast is offered");
    assert!(!p.descs[fast].contains("尚未配置") && !p.descs[fast].contains("not set up"));

    // choosing it is sent as the group name, never as a model whose id contains "s…"
    key(&mut app, &mut serve, KeyCode::Down);
    while app.popup.as_ref().unwrap().items[app.popup.as_ref().unwrap().sel] != "smart" {
        key(&mut app, &mut serve, KeyCode::Down);
    }
    key(&mut app, &mut serve, KeyCode::Enter);
    let sent = serve
        .sent
        .iter()
        .find(|l| l.contains("set_model"))
        .expect("set_model was sent");
    assert!(
        sent.contains("\"smart\"") && !sent.contains("flash-lite"),
        "{sent}"
    );

    // what serve says back is not a line in the transcript: the failed reply carries the
    // explanation and the input box grows to show it, right on its own top edge
    let filler = (1..=14)
        .map(|i| format!("第 {i} 段：模型组是一张有序名单。"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let help = format!(
        "模型组 \"smart\" 还没有配置。\n\n{filler}\n\n\"smart\": [\"tknet/b\"]\n\n写好后 /model smart"
    );
    app.pending.push((41, Pending::Model));
    app.frame(
        json!({"type": "result", "id": 41, "ok": false,
                   "error": "模型组 \"smart\" 还没有配置", "data": {"help": help}}),
        &mut serve,
    );
    let chat_before = app.lines.len();
    {
        use ratatui::{Terminal, backend::TestBackend};
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        assert!(app.note_area.height > 0, "the note is drawn");
        assert_eq!(
            app.note_area.bottom(),
            app.input_area.y,
            "glued to the input's top edge"
        );
        assert!(app.note_area.width == 80, "{:?}", app.note_area);
        let screen: Vec<String> = (0..24)
            .map(|y| {
                (0..80)
                    .map(|x| term.backend().buffer()[(x, y)].symbol().to_string())
                    .collect()
            })
            .collect();
        let shown = screen.join("\n");
        // a wide glyph fills two cells (the second blank): compare without the spaces
        let squashed = shown.replace(' ', "");
        assert!(squashed.contains("还没有配置"), "{shown}");
        // the title names the keys, and the panel leaves the chat a few rows
        assert!(
            shown.contains("Esc"),
            "how to close it is in the title: {shown}"
        );
        assert!(
            app.note_area.y >= 3,
            "the chat keeps some rows: {:?}",
            app.note_area
        );
        // a long text scrolls: only part of it is on screen at once
        assert!(
            !shown.contains("/model smart"),
            "the rest is a PgDn away: {shown}"
        );
        fn screen_text(app: &mut App, term: &mut Terminal<TestBackend>) -> String {
            term.draw(|f| app.draw(f)).unwrap();
            (0..24)
                .map(|y| {
                    (0..80)
                        .map(|x| term.backend().buffer()[(x, y)].symbol().to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        // a page at a time: a text this long takes more than one PgDn
        let mut after = String::new();
        for _ in 0..12 {
            key(&mut app, &mut serve, KeyCode::PageDown);
            after = screen_text(&mut app, &mut term);
            if after.contains("/model smart") {
                break;
            }
        }
        assert!(
            after.contains("/model smart"),
            "PgDn brings the end into view: {after}"
        );
        assert!(
            !after.replace(' ', "").contains("还没有配置"),
            "the start has scrolled off: {after}"
        );
        let mut back = String::new();
        for _ in 0..12 {
            key(&mut app, &mut serve, KeyCode::PageUp);
            back = screen_text(&mut app, &mut term);
            if back.replace(' ', "").contains("还没有配置") {
                break;
            }
        }
        assert!(
            back.replace(' ', "").contains("还没有配置"),
            "PgUp returns to the start: {back}"
        );
    }
    // nothing of it joined the transcript
    let all: String = app
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!all.contains("还没有配置"), "{all}");
    assert_eq!(app.lines.len(), chat_before);
    // Esc closes it and nothing else: no row stays reserved
    key(&mut app, &mut serve, KeyCode::Esc);
    assert!(app.input_note.is_none());
    {
        use ratatui::{Terminal, backend::TestBackend};
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        assert_eq!(app.note_area.height, 0);
    }
}

/// "/model son" ⏎ with a row highlighted: that row's whole id is the model — Enter is not
/// "run what is typed" (serve would open the picker over "son"), it is "pick this one".
#[test]
fn enter_on_a_model_row_switches_to_the_highlighted_model() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let key = |app: &mut App, serve: &mut Serve, c: KeyCode| app.key(c.into(), serve);
    app.arg_models = vec![
        "tknet/claude-sonnet-5-5".to_string(),
        "hub/sonnet-4-6".to_string(),
        "apikeyfan-max/claude-opus-5-5".to_string(),
    ];
    app.input = "/model son".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    let p = app.popup.as_ref().unwrap();
    assert!(p.kind == PopKind::Arg);
    assert_eq!(p.items.len(), 2, "{:?}", p.items);
    key(&mut app, &mut serve, KeyCode::Down);
    assert_eq!(app.popup.as_ref().unwrap().sel, 1);
    key(&mut app, &mut serve, KeyCode::Enter);
    assert!(app.popup.is_none() && app.input.is_empty());
    let sent = serve
        .sent
        .iter()
        .find(|l| l.contains("set_model"))
        .expect("set_model was sent");
    assert!(
        sent.contains("hub/sonnet-4-6"),
        "the highlighted row, whole: {sent}"
    );
    assert!(!sent.contains("\"son\""), "not the partial word: {sent}");

    // the first row, without moving: Enter picks it too
    app.input = "/model son".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    key(&mut app, &mut serve, KeyCode::Enter);
    let sent = serve
        .sent
        .iter()
        .filter(|l| l.contains("set_model"))
        .last()
        .unwrap();
    assert!(sent.contains("tknet/claude-sonnet-5-5"), "{sent}");

    // Tab is unchanged: it completes the word and nothing runs
    app.input = "/model son".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    let before = serve.sent.len();
    key(&mut app, &mut serve, KeyCode::Tab);
    assert_eq!(
        app.input.iter().collect::<String>(),
        "/model tknet/claude-sonnet-5-5"
    );
    assert_eq!(serve.sent.len(), before, "Tab completes, it does not run");

    // an exact id as typed: one candidate, nothing to choose, the menu is closed
    app.clear_input();
    app.input = "/model hub/sonnet-4-6".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    assert!(
        app.popup.is_none(),
        "exactly one candidate: the menu is closed"
    );
}

/// "/model fast" is the group name. Enter must submit that name, not the model id
/// whose letters contain f-a-s-t (flash-lite).
#[test]
fn enter_on_a_group_name_submits_the_name() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let key = |app: &mut App, serve: &mut Serve, c: KeyCode| app.key(c.into(), serve);
    app.arg_groups = vec!["fast".into(), "smart".into()];
    app.arg_models = vec![
        "ruaara/gemini-3.1-flash-lite".into(),
        "ruaara/gemini-3.5-flash-lite".into(),
        "ruaara/qwen4-35b-a3b".into(),
    ];
    app.input = "/model fast".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    assert!(
        app.popup.is_none(),
        "the exact group name is the only prefix match, so the menu stays closed"
    );
    key(&mut app, &mut serve, KeyCode::Enter);
    let sent = serve
        .sent
        .iter()
        .find(|l| l.contains("set_model"))
        .expect("set_model was sent");
    assert!(
        sent.contains("\"fast\""),
        "the group name, not a flash-lite id: {sent}"
    );
    assert!(!sent.contains("gemini"), "{sent}");
}

#[test]
fn clicking_a_command_row_of_the_completion_runs_it() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.input = "/mo".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    // the second drawn row is /mode: a click on it runs that one
    let row_y = app.popup_area.y + 1 + 1;
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 3,
            row: row_y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    assert!(
        app.picker
            .as_ref()
            .is_some_and(|p| p.kind == PickerKind::Mode)
    );
    assert!(app.popup.is_none() && app.input.is_empty());
}

#[test]
fn a_bare_resume_launch_opens_the_session_picker_once_hello_arrives() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.start_picker = true;
    let hello = json!({"type": "hello", "session": "abc", "model": "m/m", "mode": "ask"});
    app.frame(hello.clone(), &mut serve);
    let asked: Vec<String> = serve
        .sent
        .iter()
        .filter(|l| l.contains("\"sessions\""))
        .cloned()
        .collect();
    assert_eq!(asked.len(), 1, "hello asked serve for the session list");
    assert!(!app.start_picker, "and only once");
    app.frame(hello, &mut serve);
    assert_eq!(
        serve
            .sent
            .iter()
            .filter(|l| l.contains("\"sessions\""))
            .count(),
        1
    );
    // the list's reply opens the picker, as /resume does
    let req: Value = serde_json::from_str(&asked[0]).unwrap();
    app.frame(
            json!({"type": "result", "id": req["id"], "ok": true, "data": {"sessions": [
                {"id": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", "createdAt": "2026-11-01T10:00", "ago": "昨天",
                 "branch": "", "messages": 4, "cwd": "/w", "name": "", "topic": "earlier", "current": false},
                {"id": "11111111-2222-3333-4444-555555555555", "createdAt": "2026-11-27T10:00", "ago": "刚刚",
                 "branch": "", "messages": 0, "cwd": "/w", "name": "", "topic": "", "current": true}
            ]}}),
            &mut serve,
        );
    assert!(app.picker.is_some(), "the session picker is open");
    // without the launch flag a hello opens nothing
    let mut plain = App::new();
    let mut serve2 = Serve::mock();
    plain.frame(
        json!({"type": "hello", "session": "abc", "model": "m/m", "mode": "ask"}),
        &mut serve2,
    );
    assert!(plain.picker.is_none());
    assert!(!serve2.sent.iter().any(|l| l.contains("\"sessions\"")));
}

#[test]
fn history_lists_prompts_oldest_first_and_enter_jumps_to_the_chosen_one() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    // five prompts with long answers between them, so the chat scrolls well past a screen
    for i in 0..5 {
        app.push_user(&format!("第{i}问"));
        app.push((i as u8 as char).to_string().repeat(800), Tone::Text);
    }
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    assert!(app.scroll_back == 0, "starts at the bottom");
    assert!(
        app.chat_rows.len() > app.chat_area.height as usize * 2,
        "the chat really scrolls"
    );

    app.run_slash("/history", &mut serve);
    let p = app.popup.as_ref().expect("the list opens");
    assert!(p.kind == PopKind::History);
    assert_eq!(
        p.items,
        ["第0问", "第1问", "第2问", "第3问", "第4问"],
        "oldest first"
    );
    assert_eq!(p.sel, 4, "the newest is selected");
    term.draw(|f| app.draw(f)).unwrap();
    let screen = term.backend().to_string();
    assert!(screen.contains("输入历史"), "{screen}");
    assert!(screen.contains("第4问"), "the newest prompt is in the list");
    // 5 prompts, 6 rows: the list is not scrolled, so the oldest is in view as well
    assert!(screen.contains("第0问"), "{screen}");
    // the list sits where the slash completion does: right above the input rule
    assert!(app.popup_area.width == 80 && app.popup_area.height > 0);

    let key = |app: &mut App, serve: &mut Serve, c: KeyCode| app.key(c.into(), serve);
    // ↑ ×4: to the oldest, and no further
    // ↑ ×4: to the oldest, and no further — and the list stays open (a fall-through
    // would let the input box's ↑ start its own prompt history over it)
    for _ in 0..5 {
        key(&mut app, &mut serve, KeyCode::Up);
    }
    assert_eq!(
        app.popup.as_ref().expect("the list is still open").sel,
        0,
        "↑ moves to older prompts, not past the first"
    );
    key(&mut app, &mut serve, KeyCode::Down);
    assert_eq!(app.popup.as_ref().unwrap().sel, 1);
    key(&mut app, &mut serve, KeyCode::Enter);
    assert!(app.popup.is_none(), "Enter closes the list");
    assert!(app.scroll_back > 0, "the chat scrolled back to that prompt");
    // the chosen prompt's first row is the top row of the chat (the ↓ pill took a row)
    term.draw(|f| app.draw(f)).unwrap();
    let top_line = app.top_row_line();
    let prompt_lines: Vec<usize> = app
        .tone_rows()
        .iter()
        .enumerate()
        .filter(|(_, t)| **t == Tone::User)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(top_line, prompt_lines[1], "第1问 is at the top of the view");
    assert!(serve.sent.is_empty(), "jumping sends nothing");
    // jumping again from a scrolled chat lands just as exactly
    app.run_slash("/history", &mut serve);
    key(&mut app, &mut serve, KeyCode::Up);
    key(&mut app, &mut serve, KeyCode::Enter);
    term.draw(|f| app.draw(f)).unwrap();
    assert_eq!(
        app.top_row_line(),
        prompt_lines[3],
        "第3问 is at the top of the view"
    );

    // Esc only closes
    app.run_slash("/history", &mut serve);
    key(&mut app, &mut serve, KeyCode::Esc);
    assert!(app.popup.is_none());
    assert!(serve.sent.is_empty());
}

#[test]
fn history_with_no_prompts_says_so_and_the_status_emoji_opens_the_list() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/history", &mut serve);
    assert!(app.popup.is_none());
    assert!(app.lines.iter().any(|l| l.text.contains("还没有输入记录")));

    app.push_user("唯一的一问");
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let status = app.status_segments_text();
    assert!(
        status.starts_with(" 🕘 "),
        "the emoji leads the status bar: {status}"
    );
    let area = app.history_area;
    assert_eq!(area.width, 4, "the emoji and its padding, two columns wide");
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 1,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    let p = app
        .popup
        .as_ref()
        .expect("a click on the emoji opens the list");
    assert!(p.kind == PopKind::History);
    assert_eq!(p.items, ["唯一的一问"]);
    // a click on a row jumps to it
    term.draw(|f| app.draw(f)).unwrap();
    let row_y = app.popup_area.y + 1;
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 4,
            row: row_y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    assert!(app.popup.is_none(), "the click on the row accepted it");
    // ASCII mode spells the emoji as a letter
    app.ascii = true;
    assert!(app.status_segments_text().starts_with(" H "));
}

/// P0-3's acceptance criterion: a model with no price table must read 未定价/unpriced, never a
/// confident ¥0.00 — which is indistinguishable from a subscription plan whose marginal cost
/// really is zero, and hides the fact that cost is simply invisible.
/// P0-3: the status bar carries the turn's own cost beside the session total while a round
/// runs. A fresh round (nothing spent yet) keeps the session figure alone — "本轮 ¥0.00"
/// next to the total would be noise — and an idle session shows only the total.
#[test]
fn a_running_round_shows_its_own_cost_beside_the_session_total() {
    let mut app = App::new();
    app.cost_priced = true;
    app.cny_rate = 6.66;
    app.cost = 3.0;
    app.cost_cny = Some(19.98); // ¥3.00 at 6.66

    // idle: the session total alone
    app.busy = false;
    app.turn_cost_cny = Some(1.5);
    assert_eq!(app.cost_text(), "¥19.98 ($3.0000)");

    // running with the round having spent something: both, turn first
    app.busy = true;
    app.turn_cost_cny = Some(1.5);
    let both = app.cost_text();
    assert!(
        both.contains("本轮 ¥1.50") && both.contains("¥19.98"),
        "{both}"
    );

    // running but the round has not spent yet: the total alone, not a noisy ¥0.00
    app.turn_cost_cny = Some(0.0);
    app.turn_cost_usd = 0.0;
    assert_eq!(app.cost_text(), "¥19.98 ($3.0000)");

    // a frame without the CNY figures falls back to the rate
    app.turn_cost_cny = None;
    app.turn_cost_usd = 0.5;
    let fallback = app.cost_text();
    assert!(fallback.contains("¥3.33"), "0.5 × 6.66 = 3.33: {fallback}");
}

/// `/cost` (the status reply) shows the cost the way the rest of the UI does: CNY first with
/// USD beside it, 未定价/unpriced when there is no price table, and the sub-agent share only
/// when a sub-agent actually spent something.
#[test]
fn the_cost_command_shows_cny_and_the_unpriced_state() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.pending.push((1, Pending::Status));
    app.frame(
        json!({"type": "result", "id": 1, "ok": true, "data": {
            "sessionId": "abc12345", "model": "m/pricey", "mode": "ask", "cwd": "/tmp",
            "contextMessages": 7,
            "totalCostUsd": 1.2345, "totalCostCny": 8.22, "costPriced": true, "cnyRate": 6.66,
            "subAgentCostUsd": 0.5, "subAgentCostCny": 3.33,
            "sessionTokens": {"input": 1000, "output": 200, "cacheRead": 400}
        }}),
        &mut serve,
    );
    let text = app
        .lines
        .iter()
        .map(|l| l.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("¥8.22"), "CNY first: {text}");
    assert!(text.contains("$1.2345"), "USD beside it: {text}");
    assert!(text.contains("¥3.33"), "the sub-agent share: {text}");

    // an unpriced model says so rather than showing a confident ¥0.00
    let mut app2 = App::new();
    let mut serve2 = Serve::mock();
    app2.pending.push((2, Pending::Status));
    app2.frame(
        json!({"type": "result", "id": 2, "ok": true, "data": {
            "sessionId": "abc12345", "model": "m/free", "mode": "ask", "cwd": "/tmp",
            "contextMessages": 3,
            "totalCostUsd": 0.0, "totalCostCny": 0.0, "costPriced": false, "cnyRate": 6.66,
            "sessionTokens": {"input": 10, "output": 2, "cacheRead": 0}
        }}),
        &mut serve2,
    );
    let text2 = app2
        .lines
        .iter()
        .map(|l| l.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text2.contains("未定价") || text2.contains("unpriced"),
        "an unpriced model must say so: {text2}"
    );
    assert!(
        !text2.contains("¥0.00"),
        "and never a confident zero: {text2}"
    );

    // no sub-agent spend: no sub-agent clause
    let mut app3 = App::new();
    let mut serve3 = Serve::mock();
    app3.pending.push((3, Pending::Status));
    app3.frame(
        json!({"type": "result", "id": 3, "ok": true, "data": {
            "sessionId": "abc12345", "model": "m/pricey", "mode": "ask", "cwd": "/tmp",
            "contextMessages": 3,
            "totalCostUsd": 1.0, "totalCostCny": 6.66, "costPriced": true, "cnyRate": 6.66,
            "subAgentCostUsd": 0.0, "subAgentCostCny": 0.0,
            "sessionTokens": {"input": 10, "output": 2, "cacheRead": 0}
        }}),
        &mut serve3,
    );
    let text3 = app3
        .lines
        .iter()
        .map(|l| l.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !text3.contains("子代理") && !text3.contains("sub-agent"),
        "{text3}"
    );
}

#[test]
fn an_unpriced_model_shows_unpriced_rather_than_a_zero() {
    let mut app = App::new();
    app.cost = 0.0;
    app.cost_cny = Some(0.0);
    app.cost_priced = false;
    // the wording follows the UI language (the machine's locale here), so accept either —
    // what matters is that it says *unpriced* rather than a confident zero
    let unpriced = app.cost_text();
    assert!(
        unpriced == "unpriced" || unpriced == "未定价",
        "an unpriced model must say so, not show a number: {unpriced}"
    );
    assert!(
        !unpriced.contains('¥'),
        "and never a currency figure: {unpriced}"
    );

    // a priced model shows the amount, CNY first and USD beside it
    app.cost_priced = true;
    app.cost = 1.2345;
    app.cost_cny = Some(8.22);
    assert_eq!(app.cost_text(), "¥8.22 ($1.2345)");

    // a zero-cost plan is priced, so it shows ¥0.00 rather than unpriced — the two are
    // different facts and the display keeps them apart
    app.cost = 0.0;
    app.cost_cny = Some(0.0);
    assert_eq!(app.cost_text(), "¥0.00 ($0.0000)");
}

/// The CNY figure falls back to the rate when a frame predates the field (a resumed old
/// session, or a client that does not send it), so the status bar never goes blank.
#[test]
fn the_cost_falls_back_to_the_rate_when_the_frame_has_no_cny() {
    let mut app = App::new();
    app.cost_priced = true;
    app.cost = 1.0;
    app.cost_cny = None;
    app.cny_rate = 6.66;
    assert_eq!(app.cost_text(), "¥6.66 ($1.0000)");
    // a nonsense rate must not zero or invert the figure
    app.cny_rate = 0.0;
    assert_eq!(app.cost_text(), "¥6.66 ($1.0000)");
}

#[test]
fn a_narrow_status_bar_drops_the_history_emoji_before_the_cost() {
    let mut app = App::new();
    app.context_window = 1_000_000;
    app.context_tokens = 500_000;
    app.session = "abcdef123456".into();
    // at 60 columns there is room for both figures: CNY (what the bill is paid in) first
    let wide = app.status_segments_text_at(60);
    assert!(wide.starts_with(" 🕘  ¥0.00 ($0.0000) "), "{wide}");
    // at 12 the redundant USD figure is the first thing to go, and the cost keeps its place
    let tight = app.status_segments_text_at(12);
    assert!(tight.contains("¥0.00"), "{tight}: the cost stays");
    assert!(
        !tight.contains("$0.0000"),
        "{tight}: the accounting figure yields first"
    );
    assert!(
        !tight.contains('🕘'),
        "{tight}: the emoji is only a shortcut"
    );
}
