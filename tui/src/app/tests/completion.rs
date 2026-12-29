use super::*;

#[test]
fn slash_commands_stay_in_sync_with_help_and_docs() {
    let handled = handled_commands();
    assert!(
        handled.len() > 40 && handled.contains("/help"),
        "parser broke: {handled:?}"
    );
    let fmt = |s: &BTreeSet<String>| s.iter().cloned().collect::<Vec<_>>().join(" ");

    // 1. /help + Tab-completion: every handled command (aliases too) is its own SLASH entry
    let slash: BTreeSet<String> = SLASH
        .iter()
        .map(|(c, _, _)| c.split(' ').next().unwrap().to_string())
        .collect();
    let missing: BTreeSet<_> = handled.difference(&slash).cloned().collect();
    let stale: BTreeSet<_> = slash.difference(&handled).cloned().collect();
    assert!(
        missing.is_empty(),
        "add to SLASH in tui/src/app/commands.rs: {}",
        fmt(&missing)
    );
    assert!(
        stale.is_empty(),
        "remove from SLASH (no handler): {}",
        fmt(&stale)
    );

    // 2. handbook reference section: complete and nothing stale
    let handbook = include_str!("../../../../docs/handbook.md");
    let reference = handbook.split("## Slash-command reference").nth(1).unwrap();
    let firsts: BTreeSet<String> = reference
        .lines()
        .filter(|l| l.starts_with("| `/"))
        .flat_map(|l| slash_words(l.split(" | ").next().unwrap()))
        .collect();
    let missing: BTreeSet<_> = handled.difference(&firsts).cloned().collect();
    let stale: BTreeSet<_> = firsts.difference(&handled).cloned().collect();
    assert!(
        missing.is_empty(),
        "document in docs/handbook.md reference: {}",
        fmt(&missing)
    );
    assert!(
        stale.is_empty(),
        "remove from docs/handbook.md reference: {}",
        fmt(&stale)
    );

    // 3. reference's command list: may be a subset, but must not name removed commands
    let reference = include_str!("../../../../docs/reference.md");
    let list = reference
        .split("TUI commands:")
        .nth(1)
        .unwrap()
        .split("\n\n")
        .next()
        .unwrap();
    let stale: BTreeSet<_> = slash_words(list).difference(&handled).cloned().collect();
    assert!(
        stale.is_empty(),
        "remove from docs/reference.md command list: {}",
        fmt(&stale)
    );
}

#[test]
fn secret_prompt_masks_input_and_answers_without_echo() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = App::new();
    let mut serve = Serve::mock();
    // a secret_request from the ask_secret tool opens the masked prompt
    app.frame(
            json!({"type":"secret_request","request":4,"name":"LOCAL_X_API_KEY","prompt":"key for 10.0.0.2:11434"}),
            &mut serve,
        );
    assert!(app.secret.is_some(), "frame opens the prompt");
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    for c in "sk-ab".chars() {
        app.key(key(KeyCode::Char(c)), &mut serve);
    }
    let s = app.secret.as_ref().unwrap();
    assert_eq!(s.value, "sk-ab");
    assert!(app.input.is_empty(), "typing stays out of the chat draft");
    let view = app.secret_view(80).unwrap();
    let drawn: String = view
        .2
        .iter()
        .flat_map(|l| l.spans.iter().map(|sp| sp.content.to_string()))
        .collect();
    assert!(drawn.contains("•••••"), "masked display: {drawn}");
    assert!(!drawn.contains("sk-ab"), "value never rendered: {drawn}");
    // the whole screen draws the bullets, the variable name, and never the value
    let screen = {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..24u16 {
            for x in 0..100u16 {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    };
    assert!(screen.contains("•••••"), "panel drawn masked:\n{screen}");
    assert!(
        screen.contains("LOCAL_X_API_KEY"),
        "panel names the variable:\n{screen}"
    );
    assert!(!screen.contains("sk-ab"), "value never drawn:\n{screen}");
    // Enter hands the value to the waiting tool as a secret_answer command
    app.key(key(KeyCode::Enter), &mut serve);
    assert!(app.secret.is_none());
    let sent = serve.sent.last().unwrap();
    assert!(sent.contains("\"cmd\":\"secret_answer\"") && sent.contains("\"request\":4"));
    assert!(sent.contains("\"value\":\"sk-ab\""));
    // nothing shown or kept in the transcript carries the value
    assert!(!app.lines.iter().any(|l| l.text.contains("sk-ab")));
    // Esc cancels with a null value
    app.frame(
        json!({"type":"secret_request","request":5,"name":"OTHER_KEY"}),
        &mut serve,
    );
    app.key(key(KeyCode::Esc), &mut serve);
    assert!(app.secret.is_none());
    let sent = serve.sent.last().unwrap();
    assert!(sent.contains("\"request\":5") && sent.contains("\"value\":null"));
    // /secret validates the variable name; a bad one never opens a prompt
    app.run_slash("/secret bad name!", &mut serve);
    assert!(app.secret.is_none());
    app.run_slash("/secret LOCAL_10_0_0_2_11434_API_KEY", &mut serve);
    assert!(app.secret.is_some());
}

#[test]
fn stale_snapshots_ask_once_at_launch_and_enter_prunes() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // nothing stale: no question (and none later in this launch either)
    app.frame(json!({"type": "hello", "sessionId": "sess-1", "model": "m", "mode": "ask",
            "cwd": "/repo", "protocol": 1, "tools": [], "staleSnapshots": {"sessions": 0, "bytes": 0, "days": 7}}), &mut serve);
    assert!(app.picker.is_none(), "no stale snapshots: nothing to ask");
    let mut app = App::new();
    // a launch that does see them: ask, with the size in the transcript
    app.frame(json!({"type": "hello", "sessionId": "sess-2", "model": "m", "mode": "ask",
            "cwd": "/repo", "protocol": 1, "tools": [], "staleSnapshots": {"sessions": 3, "bytes": 3221225472u64, "days": 7}}), &mut serve);
    assert!(
        app.picker.as_ref().map(|p| p.kind) == Some(PickerKind::SnapshotPrune),
        "picker open"
    );
    assert!(
        app.lines.iter().any(|l| l.text.contains("3.0G")),
        "{:?}",
        app.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    let before = serve.sent.len();
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    let sent: Vec<Value> = serve.sent[before..]
        .iter()
        .map(|x| serde_json::from_str(x).unwrap())
        .collect();
    assert_eq!(sent.len(), 1, "enter sends the bare prune: {sent:?}");
    assert_eq!(sent[0]["cmd"], "snapshot");
    assert_eq!(sent[0]["action"], "prune");
    assert_eq!(sent[0]["arg"], "");
    // a third hello (another /restart) does not ask again in the same launch
    app.picker = None;
    app.frame(json!({"type": "hello", "sessionId": "sess-3", "model": "m", "mode": "ask",
            "cwd": "/repo", "protocol": 1, "tools": [], "staleSnapshots": {"sessions": 3, "bytes": 1, "days": 7}}), &mut serve);
    assert!(app.picker.is_none(), "asked once per launch");
    // "snapshotAsk": false in config.json: no question, however many are stale
    let mut app = App::new();
    app.frame(
        json!({"type": "hello", "sessionId": "sess-4", "model": "m", "mode": "ask",
            "cwd": "/repo", "protocol": 1, "tools": [], "snapshotAsk": false,
            "staleSnapshots": {"sessions": 3, "bytes": 3221225472u64, "days": 7}}),
        &mut serve,
    );
    assert!(app.picker.is_none(), "snapshotAsk false: nothing asked");
}

#[test]
fn stale_snapshot_question_yields_to_trust_and_keep_sends_nothing() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(json!({"type": "hello", "sessionId": "sess-1", "model": "m", "mode": "ask",
            "cwd": "/repo", "protocol": 1, "tools": [], "staleSnapshots": {"sessions": 1, "bytes": 2048, "days": 7}}), &mut serve);
    // trust_request arrives while the question is open: it takes the picker over
    app.frame(
        json!({"type": "trust_request", "root": "/repo", "keys": ["hooks"], "files": []}),
        &mut serve,
    );
    assert!(
        app.picker.as_ref().map(|p| p.kind) == Some(PickerKind::Trust),
        "trust wins the picker"
    );
    // the question again, second row: "keep" sends nothing and says so
    app.picker = None;
    app.snapshot_asked = false;
    app.frame(json!({"type": "hello", "sessionId": "sess-2", "model": "m", "mode": "ask",
            "cwd": "/repo", "protocol": 1, "tools": [], "staleSnapshots": {"sessions": 1, "bytes": 2048, "days": 7}}), &mut serve);
    app.picker.as_mut().unwrap().sel = 1;
    let before = serve.sent.len();
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    assert_eq!(serve.sent.len(), before, "keep sends nothing");
    assert!(app.picker.is_none(), "the question closes");
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("已保留") || l.text.contains("Kept"))
    );
}

#[test]
fn stale_snapshot_question_dont_ask_again_writes_the_config_switch() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(json!({"type": "hello", "sessionId": "sess-1", "model": "m", "mode": "ask",
            "cwd": "/repo", "protocol": 1, "tools": [], "staleSnapshots": {"sessions": 2, "bytes": 4096, "days": 7}}), &mut serve);
    assert_eq!(
        app.picker.as_ref().map(|p| p.items.len()),
        Some(3),
        "prune / keep / don't ask again"
    );
    app.picker.as_mut().unwrap().sel = 2;
    let before = serve.sent.len();
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    let sent: Vec<Value> = serve.sent[before..]
        .iter()
        .map(|x| serde_json::from_str(x).unwrap())
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["cmd"], "set_snapshot_ask");
    assert_eq!(sent[0]["snapshotAsk"], false);
    app.frame(
        json!({"type": "result", "id": sent[0]["id"], "ok": true, "data": {"snapshotAsk": false}}),
        &mut serve,
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("不再询问") || l.text.contains("no launch question")),
        "the confirmation is shown"
    );
}

#[test]
fn snapshot_text_lists_sizes_and_reports_a_prune_in_both_languages() {
    use crate::lang::Lang;
    let id = "11111111-2222-3333-4444-aaaaaaaaaaaa";
    let size = serde_json::json!({
        "dir": "/h/snapshots",
        "totalBytes": 3 * 1024 * 1024 * 1024u64,
        "staleDays": 7,
        "sessions": [
            { "id": id, "bytes": 3 * 1024 * 1024 * 1024u64, "files": 5, "mtimeMs": 0, "idleMs": 180_000,
              "cwd": "/w", "name": "", "topic": "fix pricing\nmore" },
            { "id": "gone", "bytes": 2048, "files": 0, "mtimeMs": 0, "idleMs": 86_400_000u64 * 12,
              "cwd": null, "name": null, "topic": null }
        ]
    });
    let zh = with_lang(Lang::Zh, || snapshot_text(&size));
    assert!(
        zh.starts_with("快照 · 3.0G · 2 个会话 · /h/snapshots\n\n"),
        "{zh}"
    );
    // the live row: the id's last part, the size, the file count, how long idle, cwd · first topic line
    assert!(
        zh.contains("aaaaaaaaaaaa…")
            && zh.contains("3.0G")
            && zh.contains("3m")
            && zh.contains("/w · fix pricing"),
        "{zh}"
    );
    assert!(!zh.contains("more"), "the topic is its first line only");
    // a session whose log is gone: no cwd; an empty dir has no idle clock either
    assert!(
        zh.contains("gone") && zh.contains("2K") && zh.contains("—") && zh.contains("（会话已删）"),
        "{zh}"
    );
    assert!(
        !zh.contains("12d"),
        "files == 0 shows a dash, not an idle time"
    );
    let en = with_lang(Lang::En, || snapshot_text(&size));
    assert!(
        en.starts_with("Snapshots · 3.0G · 2 sessions · /h/snapshots\n\n"),
        "{en}"
    );
    assert!(
        en.contains("(session gone)")
            && en.contains("cwd · topic")
            && en.contains("/snapshot prune cleans up"),
        "{en}"
    );

    let pruned = serde_json::json!({
        "dir": "/h/snapshots", "current": "live", "staleDays": 7,
        "removed": [ { "id": id, "bytes": 1024, "files": 1, "mtimeMs": 0 } ],
        "freedBytes": 1024,
        "kept": [ { "id": "live", "bytes": 2048, "reason": "current" }, { "id": "recent", "bytes": 1, "reason": "recent" } ]
    });
    let zh = with_lang(Lang::Zh, || snapshot_text(&pruned));
    assert!(
        zh.starts_with("已清理 1 个会话 · 释放 1K · /h/snapshots\n\n"),
        "{zh}"
    );
    assert!(
        zh.contains("删除  aaaaaaaaaaaa…") && zh.contains("1K"),
        "{zh}"
    );
    assert!(
        zh.contains("保留  live") && zh.contains("2K") && zh.contains("当前会话"),
        "{zh}"
    );
    assert!(
        zh.contains("保留  recent") && zh.contains("7 天内有活动"),
        "{zh}"
    );
    let en = with_lang(Lang::En, || snapshot_text(&pruned));
    assert!(
        en.contains("Pruned 1 sessions · freed 1K") && en.contains("removed  aaaaaaaaaaaa…"),
        "{en}"
    );
    assert!(
        en.contains("current session") && en.contains("active within 7 days"),
        "{en}"
    );

    let nothing = serde_json::json!({ "dir": "/h/snapshots", "current": "live", "staleDays": 3, "removed": [], "freedBytes": 0, "kept": [] });
    assert!(
        with_lang(Lang::En, || snapshot_text(&nothing))
            .contains("Nothing to prune (sessions idle 3+ days)")
    );
    assert!(with_lang(Lang::Zh, || snapshot_text(&nothing)).contains("没有可清理的"));
}

#[test]
fn tab_completion_reaches_single_word_commands() {
    let mut app = App::new();
    app.input = "/ta".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    let popup = app.popup.as_ref().expect("completion popup");
    assert!(
        popup.items.iter().any(|i| i == "/tasks"),
        "{:?}",
        popup.items
    );
}

#[test]
fn import_routes_to_serve_and_reports_imported_and_skipped() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // bad / missing source: usage, nothing sent
    app.run_slash("/import", &mut serve);
    app.run_slash("/import cursor", &mut serve);
    assert!(serve.sent.is_empty());
    assert!(app.lines.iter().any(|l| l.text.contains("用法：/import")));

    app.run_slash("/import claude-code", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "import");
    assert_eq!(sent["source"], "claude-code");
    assert!(sent.get("path").is_none());
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {
                "imported": ["bash:git status", "path:src"],
                "skipped": [{"raw": "Dangerous(*)", "reason": "unknown tool"}]}}),
        &mut serve,
    );
    let all: String = app
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        all.contains("已导入 2 条") && all.contains("+ bash:git status"),
        "{all}"
    );
    assert!(
        all.contains("Dangerous(*)") && all.contains("unknown tool"),
        "{all}"
    );

    // codex takes an optional config.toml path; other sources ignore extras
    app.run_slash("/import codex ./c.toml", &mut serve);
    let codex: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(codex["path"], "./c.toml");
    app.run_slash("/import grok extra", &mut serve);
    let grok: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    assert!(grok.get("path").is_none());
    app.frame(
        json!({"type": "result", "id": grok["id"], "ok": false, "error": "import grok: ENOENT"}),
        &mut serve,
    );
    assert!(
        app.lines
            .last()
            .unwrap()
            .text
            .contains("import grok: ENOENT")
    );
}

#[test]
fn permissions_command_lists_adds_and_removes() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/permissions", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "permissions_list");
    app.frame(
        json!({
            "type": "result", "id": sent["id"], "ok": true,
            "data": {"allow": [{"rule": "bash:rm", "note": "allow bash commands with this prefix"}]}
        }),
        &mut serve,
    );
    assert!(app.picker.as_ref().unwrap().kind == PickerKind::Permissions);
    assert!(
        app.picker
            .as_ref()
            .unwrap()
            .items
            .iter()
            .any(|i| i.id == "bash:rm")
    );
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut serve,
    );

    app.run_slash("/permissions add bash:git push", &mut serve);
    let sent2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent2["cmd"], "permissions_add");
    assert_eq!(sent2["rule"], "bash:git push");

    app.run_slash("/permissions rm bash:rm", &mut serve);
    let sent3: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    assert_eq!(sent3["cmd"], "permissions_remove");
    assert_eq!(sent3["rule"], "bash:rm");
}

#[test]
fn editor_uses_dollar_editor_and_multiline_switches_enter() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    unsafe {
        std::env::set_var("EDITOR", "cat");
        std::env::remove_var("VISUAL");
    }
    app.run_slash("/editor", &mut serve);
    let req = app.nvim_request.as_ref().expect("editor request queued");
    assert_eq!(req.editor.executable, "cat");
    assert_eq!(req.target, NvimTarget::Draft);
    unsafe {
        std::env::remove_var("EDITOR");
    }

    // /editor without EDITOR/VISUAL reports and keeps the draft
    app.nvim_request = None;
    app.run_slash("/editor", &mut serve);
    assert!(app.nvim_request.is_none());
    assert!(app.lines.iter().any(|l| l.text.contains("$EDITOR")));

    // /multiline: default Enter sends; after toggling it inserts a newline
    let mut app2 = App::new();
    app2.input = "hi".chars().collect();
    app2.cursor = 2;
    app2.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    assert_eq!(serve.sent.len(), 1, "default: Enter sends");

    app2.run_slash("/multiline", &mut serve);
    app2.input = "hi".chars().collect();
    app2.cursor = 2;
    app2.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    assert_eq!(serve.sent.len(), 1, "toggled: Enter does not send");
    assert_eq!(app2.input.iter().collect::<String>(), "hi\n");
}

#[test]
fn a_leading_file_path_is_a_prompt_not_a_slash_command() {
    let dir = std::env::temp_dir().join("tango-path-prompt");
    let _ = std::fs::create_dir_all(dir.join("sub dir"));
    let file = dir.join("发文 手册.md");
    std::fs::write(&file, "x").unwrap();
    let f = file.to_string_lossy().to_string();
    let d = dir.to_string_lossy().to_string();

    // bare path → read it; path + text → "文件：" line then the text
    assert_eq!(
        file_prompt(&f).unwrap(),
        format!("文件：{f}\n请阅读这个文件，理解它的内容。")
    );
    assert_eq!(
        file_prompt(&format!("{f}  总结一下")).unwrap(),
        format!("文件：{f}\n总结一下")
    );
    // quoted and backslash-escaped (drag and drop) forms, and a directory
    assert_eq!(leading_path(&format!("'{f}' 看看")).unwrap().0, f);
    #[cfg(not(windows))] // drag and drop escapes spaces on macOS; Windows Terminal quotes the path instead
    assert_eq!(leading_path(&f.replace(' ', "\\ ")).unwrap().0, f);
    assert!(
        file_prompt(&d)
            .unwrap()
            .starts_with(&format!("目录：{d}\n"))
    );
    // real commands, missing paths and plain text are left alone
    assert!(file_prompt("/help").is_none());
    assert!(file_prompt("/model qwen").is_none());
    assert!(file_prompt("/no/such/file.md 看看").is_none());
    assert!(
        file_prompt("看看 /tmp").is_none(),
        "a path later in the text is not touched"
    );

    // end to end: Enter sends a prompt, no "unknown command"
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.input = format!("{f} 总结一下").chars().collect();
    app.cursor = app.input.len();
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "prompt");
    assert_eq!(sent["text"], format!("文件：{f}\n总结一下"));
    assert!(!app.lines.iter().any(|l| l.text.contains("unknown command")));

    // a path-looking command that does not exist gets a file-not-found message
    app.run_slash("/users/nobody/x.md", &mut serve);
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("找不到文件或目录"))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn trust_request_asks_once_and_a_yes_restarts_serve() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.session_full = "sess-1".into();
    app.session_holds_content = true; // something was said in it: it is resumed
    app.frame(
        json!({"type": "trust_request", "root": "/repo", "keys": ["hooks"],
            "files": ["/repo/.tango/config.json"]}),
        &mut serve,
    );
    assert!(app.picker.as_ref().unwrap().kind == PickerKind::Trust);
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("/repo/.tango/config.json"))
    );
    app.picker = None;
    app.run_slash("/trust yes", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "set_trust");
    assert_eq!(sent["trusted"], true);
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
            "data": {"trusted": true, "root": "/repo", "gated": ["hooks"], "reload": true}}),
        &mut serve,
    );
    assert_eq!(
        app.restart.as_ref().and_then(|r| r.resume.as_deref()),
        Some("sess-1"),
        "a session with something in it is resumed"
    );
    assert!(app.quit);
}

#[test]
fn trust_picker_enter_after_hello_sends_set_trust() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type": "hello", "sessionId": "sess-9", "model": "m", "mode": "ask",
            "cwd": "/repo", "protocol": 1, "tools": []}),
        &mut serve,
    );
    app.frame(
        json!({"type": "trust_request", "root": "/repo", "keys": ["hooks"], "files": []}),
        &mut serve,
    );
    assert!(
        app.picker.as_ref().map(|p| p.kind) == Some(PickerKind::Trust),
        "picker open"
    );
    let before = serve.sent.len();
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    let cmds: Vec<String> = serve.sent[before..]
        .iter()
        .map(|x| {
            serde_json::from_str::<Value>(x).unwrap()["cmd"]
                .as_str()
                .unwrap_or("")
                .to_string()
        })
        .collect();
    assert!(cmds.contains(&"set_trust".to_string()), "sent: {cmds:?}");
}

#[test]
fn trust_status_without_gated_keys_does_not_ask() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/trust", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "trust_status");
    app.frame(json!({"type": "result", "id": sent["id"], "ok": true,
            "data": {"root": "/repo", "trusted": null, "gated": [], "line": "配置：全局 ✓ · 项目 ✓"}}), &mut serve);
    assert!(app.picker.is_none());
    assert!(app.lines.iter().any(|l| l.text.contains("全局 ✓")));
    app.run_slash("/trust maybe", &mut serve);
    assert_eq!(serve.sent.len(), 1, "bad argument: usage only");
}

#[test]
fn config_keymap_cd_pwd_add_dir_wire_up() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/config", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "config_show");
    app.frame(json!({"type": "result", "id": sent["id"], "ok": true,
            "data": {"config": {"theme": "dark", "extraDirs": ["/x"]}, "path": "/home/config.json"}}), &mut serve);
    assert!(
        app.viewer
            .as_ref()
            .unwrap()
            .text
            .contains("/home/config.json")
    );
    app.run_slash("/keymap", &mut serve);
    assert!(app.viewer.as_ref().unwrap().text.contains("expandTools"));
    app.run_slash("/pwd", &mut serve);
    let sent3: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent3["cmd"], "pwd");
    app.frame(
        json!({"type": "result", "id": sent3["id"], "ok": true, "data": {"cwd": "/w"}}),
        &mut serve,
    );
    app.run_slash("/version", &mut serve);
    let sentv: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sentv["cmd"], "version");
    app.frame(
            json!({"type": "result", "id": sentv["id"], "ok": true, "data": {"version": "0.0.1", "protocol": 1,
                "commit": "abc1234 2026-11-30", "dirty": true, "platform": "darwin-arm64",
                "root": "/opt/tango", "model": "mock/mock"}}),
            &mut serve,
        );
    let text = app
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("tango 0.0.1") && text.contains("abc1234") && text.contains("/opt/tango"),
        "{text}"
    );
    assert!(
        text.contains(env!("CARGO_PKG_VERSION")),
        "TUI version shown: {text}"
    );
    assert!(
        text.contains("platform  darwin-arm64") && !text.contains("node"),
        "no node line in a Rust-only build: {text}"
    );
    serve.sent.pop();
    app.run_slash("/cd sub", &mut serve);
    let sent4: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    assert_eq!(sent4["cmd"], "cd");
    assert_eq!(sent4["dir"], "sub");
    app.run_slash("/cd", &mut serve);
    let sent5: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent5["cmd"], "cwds");
}

#[test]
fn missing_cwd_opens_a_picker_and_a_typed_path_switches() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({"type": "cwd_missing", "cwd": "/gone", "dirs": ["/Users/lucas/tango", "/tmp"]}),
        &mut serve,
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("工作目录不存在：/gone"))
    );
    let picker = app.picker.as_ref().unwrap();
    assert_eq!(picker.kind, PickerKind::Cwd);
    assert_eq!(picker.items[0].id, "/Users/lucas/tango");
    assert_eq!(picker.items.last().unwrap().id, "__input__");
    app.accept_picker(&mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "cd");
    assert_eq!(sent["dir"], "/Users/lucas/tango");

    app.frame(
        json!({"type": "cwd_missing", "cwd": "/gone", "dirs": ["/tmp"]}),
        &mut serve,
    );
    app.picker.as_mut().unwrap().query = "/Users/lucas/other".into();
    app.accept_picker(&mut serve);
    let sent2: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent2["dir"], "/Users/lucas/other");

    app.frame(
        json!({"type": "cwd_missing", "cwd": "/gone", "dirs": ["/tmp"]}),
        &mut serve,
    );
    let last = app.picker.as_ref().unwrap().items.len() - 1;
    app.picker.as_mut().unwrap().sel = last;
    app.accept_picker(&mut serve);
    assert!(app.picker.is_none());
    assert_eq!(app.input.iter().collect::<String>(), "/cd ");
}

#[test]
fn init_and_doctor_wire_up() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/init", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "init");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"path": "/w/AGENTS.md"}}),
        &mut serve,
    );
    assert!(app.lines.iter().any(|l| l.text.contains("AGENTS.md")));

    app.run_slash("/doctor", &mut serve);
    let sent2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent2["cmd"], "doctor");
    app.frame(
        json!({"type": "result", "id": sent2["id"], "ok": true,
        "data": {"checks": [
            {"name": "git", "ok": true, "detail": "repo detected"},
            {"name": "model key", "ok": false, "detail": "no key"}
        ]}}),
        &mut serve,
    );
    let v = app.viewer.as_ref().unwrap();
    assert!(v.text.contains("✓"));
    assert!(v.text.contains("✗"));
    assert!(v.text.contains("no key"));
}

#[test]
fn debug_zip_reports_path() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/debug-zip", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "debug_zip");
    app.frame(json!({"type": "result", "id": sent["id"], "ok": true, "data": {"path": "/w/d.zip", "format": "zip"}}), &mut serve);
    assert!(app.lines.iter().any(|l| l.text.contains("/w/d.zip")));
}
#[test]
fn at_file_expansion_follows_the_serve_cwd_after_cd() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // serve moved to /tmp-at/sub via hello; the file lives there, not in the TUI process cwd
    let base = std::env::temp_dir().join("tango-at-cd");
    let sub = base.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("target.txt"), "content-from-sub\n").unwrap();
    app.frame(
        json!({"type": "hello", "sessionId": "1", "model": "m", "mode": "ask",
            "cwd": sub.to_str().unwrap(), "tools": []}),
        &mut serve,
    );
    app.input = "review @target.txt".chars().collect();
    app.cursor = app.input.len();
    app.send_prompt(&mut serve);
    let sent: Value = serde_json::from_str(
        &serve
            .sent
            .iter()
            .find(|s| s.contains("\"cmd\":\"prompt\""))
            .expect("the prompt went out"),
    )
    .unwrap();
    assert!(
        sent["text"].to_string().contains("content-from-sub"),
        "@target.txt must resolve against the serve cwd, got: {}",
        sent["text"]
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn full_width_space_in_the_input_is_a_token_boundary_not_a_panic() {
    // a pasted HK01 headline: 「崛起　香港」 holds U+3000, whitespace 3 bytes wide
    let text = "23日，于承忠博士于香港01发文《来稿｜深圳靠「试错」崛起\u{3000}香港「敢拼」的勇气去了哪里？》，文章写到：";
    // bracketed paste: the whole text lands, then the popup refresh scans the token
    let mut app = App::new();
    app.insert_paste(text);
    app.refresh_popup();
    assert!(app.popup.is_none());
    // typed one char at a time (an IME commit): every key refreshes the popup as well
    let mut app = App::new();
    let mut serve = Serve::mock();
    for c in text.chars() {
        app.key(
            crossterm::event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            &mut serve,
        );
    }
    let s: String = app.input.iter().collect();
    assert_eq!(s, text);
    assert_eq!(app.cursor, app.input.len());
    // after the full-width space the token is the rest of the line
    let (tok, start, end) = app.token_at_cursor();
    assert_eq!(&s[start..end], "香港「敢拼」的勇气去了哪里？》，文章写到：");
    assert_eq!(tok, s[start..end]);
    // before it, the token ends at the full-width space
    app.cursor = 5;
    let (tok, start, end) = app.token_at_cursor();
    assert_eq!(
        &s[start..end],
        "23日，于承忠博士于香港01发文《来稿｜深圳靠「试错」崛起"
    );
    assert_eq!(tok, s[start..end]);
}

#[test]
fn at_file_popup_after_multi_byte_whitespace_replaces_the_token() {
    let mut app = App::new();
    let base = std::env::temp_dir().join("tango-fw-space");
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("target.txt"), "content\n").unwrap();
    app.serve_cwd = Some(base.clone());
    // an NBSP (2 bytes) earlier in the line, a full-width space right before the token
    let text = "深圳\u{00a0}靠「试错」崛起\u{3000}@targ";
    app.input = text.chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    let items = app.popup.as_ref().map(|p| p.items.clone());
    assert_eq!(items, Some(vec!["@target.txt".to_string()]));
    app.accept_popup();
    assert_eq!(
        app.input.iter().collect::<String>(),
        "深圳\u{00a0}靠「试错」崛起\u{3000}@target.txt"
    );
    assert_eq!(app.cursor, app.input.len());
    let _ = std::fs::remove_dir_all(&base);
}

/// `/todo update` hands the model the list **as numbered**, so its verdict can name rows the
/// person can see, and asks for `?prune` (retire) plus `?todos` (the work turned up more).
#[test]
fn todo_update_sends_a_numbered_review_prompt() {
    let dir = std::env::temp_dir().join(format!("tango-todo-up-{}", std::process::id()));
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
    let before = serve.sent.len();
    app.run_slash("/todo update", &mut serve);
    assert_eq!(serve.sent.len(), before + 1, "one prompt went out");
    let sent: Value = serde_json::from_str(&serve.sent[before]).unwrap();
    let text = sent["text"].as_str().unwrap();
    assert!(text.contains("1. 修登录 bug"), "{text}");
    assert!(text.contains("2. 补回归测试"), "{text}");
    assert!(
        text.contains("3. 改用连接池"),
        "model rows are numbered too: {text}"
    );
    assert!(
        text.contains("?prune") && text.contains("?todos"),
        "both blocks asked for"
    );
    // the chat shows the short label, not the whole review instruction
    assert!(
        app.lines.iter().any(|l| l.text.contains("更新待办")),
        "{:?}",
        app.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// An empty list has nothing to review: no prompt, no turn.
#[test]
fn todo_update_on_an_empty_list_sends_nothing() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let before = serve.sent.len();
    app.run_slash("/todo update", &mut serve);
    assert_eq!(serve.sent.len(), before, "no turn was started");
    assert!(app.lines.iter().any(|l| l.text.contains("待办是空的")));
}

/// A `?prune` block retires exactly the rows it names. The numbering refers to the snapshot,
/// so rows that vanished in between (a new prompt retires the heuristic questions) cannot
/// shift a deletion onto an innocent row.
#[test]
fn prune_block_removes_the_named_rows_and_survives_a_shifted_list() {
    let dir = std::env::temp_dir().join(format!("tango-todo-prune-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.notes_home = Some(dir.clone());
    for text in ["一", "二", "三", "四", "五"] {
        app.todos.push(TodoItem::note(text));
    }
    app.todo_review = app.todos.clone();
    // row 2 (二) turned out to be a heuristic question that has since left the list: the live
    // list is one shorter than the snapshot the model was shown
    app.todos.remove(1);
    assert_eq!(app.todos.len(), 4);

    app.stream = "?prune\n1\n4\n".into();
    app.commit_stream();
    let left: Vec<String> = app
        .todos
        .iter()
        .map(|t| match &t.kind {
            TodoKind::Note { text, .. } => text.clone(),
            _ => "?".into(),
        })
        .collect();
    // named 1 (一) and 4 (四) of the snapshot — not 1 and 3 of the shifted live list
    assert_eq!(
        left,
        vec!["三", "五"],
        "resolved by snapshot identity: {left:?}"
    );
    assert!(app.lines.iter().any(|l| l.text.contains("移出 2 条")));
    assert!(
        !app.lines.iter().any(|l| l.text.contains("?prune")),
        "the marker never shows raw"
    );
    // the file follows
    let saved = std::fs::read_to_string(app.notes_file().unwrap()).unwrap();
    assert!(!saved.contains("一") && !saved.contains("四") && saved.contains("三"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `?prune` and `?todos` in one reply: retire what the work finished, add what it revealed.
#[test]
fn prune_and_todos_apply_together_in_one_reply() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.todos.push(TodoItem::note("修冷启动挂起"));
    app.todos.push(TodoItem::note("补回归测试"));
    app.todo_review = app.todos.clone();
    app.stream =
        "两件事已经在改别的地方时顺手做掉了。\n?prune\n1\n2\n?todos\n- 查 decode 变慢\n".into();
    app.commit_stream();
    assert_eq!(
        app.todos.len(),
        1,
        "both notes retired, one suggestion added"
    );
    assert!(matches!(&app.todos[0].kind, TodoKind::Suggest { text } if text == "查 decode 变慢"));
}

/// A replayed reply must not prune twice. `/resume` re-parses stored assistant text through
/// this same code, and a second pass that obeyed the numbers would delete whatever now sits at
/// those positions — rows the review never mentioned.
#[test]
fn a_replayed_prune_block_deletes_nothing() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.todos.push(TodoItem::note("真待办"));
    app.todos.push(TodoItem::note("还有一条"));
    app.todo_review = app.todos.clone();
    app.stream = "?prune\n1\n".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 1, "the first pass retired row 1");
    // now the same stored text is parsed again (a /resume redraw) against a list that has
    // changed since: row 1 is a different item, and must survive
    app.todos.push(TodoItem::note("新加的"));
    app.stream = "?prune\n1\n".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 2, "the replay changed nothing");
    assert!(app.lines.iter().any(|l| l.text.contains("跳过 ?prune")));
}

/// Numbers that were not on the reviewed list are skipped, and a reply naming only bad ones
/// leaves the list untouched with a warning.
#[test]
fn prune_numbers_off_the_list_are_skipped() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.todos.push(TodoItem::note("甲"));
    app.todo_review = app.todos.clone();
    app.stream = "?prune\n9\n".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 1, "row 9 never existed");
    assert!(app.lines.iter().any(|l| l.text.contains("都不在那份清单")));
}

#[test]
fn todos_block_auto_adds_and_renders_without_the_raw_marker() {
    let mut app = App::new();
    app.stream =
        "核对日志发现三件事。\n?todos\n- 修冷启动挂起\n- 修 bge-m3 探测失败\n- 查 decode 变慢\n"
            .into();
    app.commit_stream();
    let sugg: Vec<String> = app
        .todos
        .iter()
        .filter_map(|t| match &t.kind {
            TodoKind::Suggest { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        sugg,
        vec!["修冷启动挂起", "修 bge-m3 探测失败", "查 decode 变慢"]
    );
    assert!(app.lines.iter().any(|l| l.text.contains("已记入待办 3 项")));
    assert!(app.lines.iter().any(|l| l.text.contains("1. 修冷启动挂起")));
    assert!(
        !app.lines.iter().any(|l| l.text.contains("?todos")),
        "the marker never shows raw"
    );
    // numbered items work too, and a replay does not duplicate
    app.stream = "?todos\n1. 修冷启动挂起\n2. 补回归测试\n".into();
    app.commit_stream();
    assert_eq!(
        app.todos
            .iter()
            .filter(|t| matches!(&t.kind, TodoKind::Suggest { text } if text == "修冷启动挂起"))
            .count(),
        1
    );
    assert!(
        app.todos
            .iter()
            .any(|t| matches!(&t.kind, TodoKind::Suggest { text } if text == "补回归测试"))
    );
}

#[test]
fn prose_mentioning_a_marker_is_not_a_directive() {
    let mut app = App::new();
    // backticked mentions, quoted mentions and mid-line talk *about* the markers
    app.stream = "核对：`?todos` 只是标记名\n「?todos fold line is clickable」是描述\n?choice 的选项会进待办\n完成。?done 判定由模型给出\n`?suggest` 也收在列表里".into();
    app.commit_stream();
    assert!(
        app.todos.is_empty(),
        "no bogus todos: {:?}",
        app.todos
            .iter()
            .map(|t| format!("{:?}", t.kind))
            .collect::<Vec<_>>()
    );
    assert!(app.choices.is_none(), "no bogus choice panel");
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("?todos 只是标记名")),
        "prose stays prose"
    );
    // a real block still parses
    app.stream = "?todos\n- 真待办".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 1);
}

#[test]
fn the_todos_fold_line_clicks_open_todo() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let block: String = (1..=7).map(|i| format!("- 问题{i}\n")).collect();
    app.stream = format!("?todos\n{block}");
    app.commit_stream();
    t.draw(|f| app.draw(f)).unwrap();
    let r = app.todos_fold_area;
    assert!(r.width > 0, "the fold line is hit-testable");
    // hover lights the fold row like the other clickable rows
    mouse(&mut app, &mut serve, MouseEventKind::Moved, r.x + 2, r.y);
    assert!(app.todos_fold_hover);
    t.draw(|f| app.draw(f)).unwrap();
    let cell = &t.backend().buffer()[(r.x + 2, r.y)];
    assert!(
        cell.style().add_modifier.contains(Modifier::BOLD),
        "hover tone on the fold row"
    );
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Moved,
        r.x + 2,
        r.y + 1,
    );
    assert!(!app.todos_fold_hover, "moving off clears the hover");
    t.draw(|f| app.draw(f)).unwrap();
    let cell = &t.backend().buffer()[(r.x + 2, r.y)];
    assert!(
        !cell.style().add_modifier.contains(Modifier::BOLD),
        "hover tone gone off the row"
    );
    let (x, y) = (r.x + 2, r.y);
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        x,
        y,
    );
    assert!(app.todo_manage, "clicking the fold line opens /todo");
}

#[test]
fn paste_chip_shows_a_preview_on_cursor_and_enter_expands_it() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let text = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8";
    app.input = text.chars().collect();
    app.pastes.push(PastedSpan {
        start: 0,
        end: app.input.len(),
        id: 1,
        extra_lines: 7,
        image: None,
        expanded: false,
    });
    app.cursor = 0;
    t.draw(|f| app.draw(f)).unwrap();
    assert!(
        app.paste_preview_area.width > 0,
        "cursor on the chip draws the preview"
    );
    // Enter expands instead of sending
    app.key(KeyCode::Enter.into(), &mut serve);
    assert!(app.pastes[0].expanded);
    assert!(serve.sent.is_empty(), "Enter on a chip expands, not sends");
    t.draw(|f| app.draw(f)).unwrap();
    assert_eq!(
        app.paste_preview_area.width, 0,
        "expanded text needs no preview"
    );
    // hover previews too, even with the cursor elsewhere
    let mut app = App::new();
    let mut serve = Serve::mock();
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    app.input = text.chars().collect();
    app.pastes.push(PastedSpan {
        start: 0,
        end: app.input.len(),
        id: 1,
        extra_lines: 7,
        image: None,
        expanded: false,
    });
    app.cursor = app.input.len();
    t.draw(|f| app.draw(f)).unwrap();
    assert_eq!(app.paste_preview_area.width, 0);
    let (hx, hy) = (app.input_area.x + 3, app.input_area.y);
    mouse(&mut app, &mut serve, MouseEventKind::Moved, hx, hy);
    t.draw(|f| app.draw(f)).unwrap();
    assert!(app.paste_preview_area.width > 0, "hover draws the preview");
}

#[test]
fn a_long_todos_block_previews_five_in_chat_but_all_land_in_todo() {
    let mut app = App::new();
    let block: String = (1..=7).map(|i| format!("- 问题{i}\n")).collect();
    app.stream = format!("?todos\n{block}");
    app.commit_stream();
    let sugg = app
        .todos
        .iter()
        .filter(|t| matches!(&t.kind, TodoKind::Suggest { .. }))
        .count();
    assert_eq!(sugg, 7, "all items land in /todo");
    assert!(app.lines.iter().any(|l| l.text.contains("已记入待办 7 项")));
    assert!(app.lines.iter().any(|l| l.text.contains("5. 问题5")));
    assert!(
        !app.lines.iter().any(|l| l.text.contains("6. 问题6")),
        "chat previews only five"
    );
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("其余 2 项已入待办"))
    );
}

#[test]
fn cd_tab_completes_paths_and_lists_dirs_enter_switches() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let base = std::env::temp_dir().join("tango-cd-complete");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("alpha")).unwrap();
    std::fs::create_dir_all(base.join("beta")).unwrap();
    std::fs::write(base.join("alpha.txt"), "x").unwrap();
    app.serve_cwd = Some(base.clone());
    app.input = "/cd al".chars().collect();
    app.cursor = app.input.len();
    app.key(KeyCode::Tab.into(), &mut serve);
    let p = app.popup.as_ref().expect("path list");
    assert!(matches!(p.kind, PopKind::Arg));
    assert!(p.items.iter().any(|i| i == "alpha/"), "{:?}", p.items);
    assert!(
        !p.items.iter().any(|i| i.contains("alpha.txt")),
        "files are not cd targets"
    );
    // Enter switches to the highlighted dir
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "cd");
    assert_eq!(sent["dir"], "alpha/");
    // bare /cd + Tab opens the remembered-dir picker (asks serve for cwds)
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.input = "/cd".chars().collect();
    app.cursor = app.input.len();
    app.key(KeyCode::Tab.into(), &mut serve);
    assert!(serve.sent.last().unwrap().contains("\"cwds\""));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn lsp_calls_summarize_op_path_line_and_symbol() {
    let s = |v: Value| App::call_summary(&v);
    assert_eq!(
        s(json!({"op": "definition", "path": "src/a.ts", "line": 12, "symbol": "add"})),
        "definition · src/a.ts:12 add"
    );
    assert_eq!(
        s(json!({"op": "workspace_symbols", "path": "src/a.ts", "query": "Lsp"})),
        "workspace_symbols · src/a.ts Lsp"
    );
    assert_eq!(
        s(json!({"op": "symbols", "path": "src/a.ts"})),
        "symbols · src/a.ts"
    );
    assert_eq!(
        s(json!({"path": "src/a.ts"})),
        "src/a.ts",
        "other tools unchanged"
    );
}

#[test]
fn fuzzy_files_ranks_name_matches_before_path_matches() {
    let files: Vec<String> = [
        "src/core/tools/search.ts",
        "tests/search-tools.test.ts",
        "src/serve.ts",
        "docs/handbook.md",
        "src/core/context.ts",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    // substring of the name first (shorter path wins), then subsequences
    assert_eq!(
        fuzzy_files("search", &files),
        vec!["src/core/tools/search.ts", "tests/search-tools.test.ts"]
    );
    assert_eq!(
        fuzzy_files("SRV", &files),
        vec!["src/serve.ts"],
        "case-insensitive subsequence of the name"
    );
    assert_eq!(
        fuzzy_files("coctx", &files),
        vec!["src/core/context.ts"],
        "subsequence across directories"
    );
    assert!(fuzzy_files("zzz", &files).is_empty());
    assert!(fuzzy_files("", &files).is_empty());
}

/// `@` on its own lists the working directory at once: no letter of a name needed first.
#[test]
fn at_alone_lists_the_working_directory_as_it_is_typed() {
    let base = at_dir();
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.serve_cwd = Some(base.clone());
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('@'), KeyModifiers::NONE),
        &mut serve,
    );
    let items = app
        .popup
        .as_ref()
        .map(|p| p.items.clone())
        .unwrap_or_default();
    assert_eq!(
        items,
        vec![
            "@.hidden".to_string(),
            "@README.md".to_string(),
            "@docs/".to_string(),
            "@notes.md".to_string()
        ],
        "the list is there the moment @ is typed"
    );
    // each letter narrows it; a path that ends with '/' lists that directory
    for c in "do".chars() {
        app.key(
            crossterm::event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            &mut serve,
        );
    }
    assert_eq!(
        app.popup.as_ref().map(|p| p.items.clone()),
        Some(vec!["@docs/".to_string()])
    );
    // the same for a bare @ after other words, cursor at the end
    app.input = "see @".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    assert_eq!(
        app.popup.as_ref().map(|p| p.items.len()),
        Some(4),
        "@ at the end of a sentence lists too"
    );
    // a space after it closes it: the cursor is no longer in the @token
    app.input = "see @ ".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    assert!(app.popup.is_none(), "after a space the @token is over");
    // and Enter on the bare-@ list picks a row, as for any other @token
    app.input = "@".chars().collect();
    app.cursor = 1;
    app.refresh_popup();
    app.popup.as_mut().unwrap().sel = 2;
    app.accept_popup();
    assert_eq!(app.input.iter().collect::<String>(), "@docs/");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn at_file_popup_finds_repo_files_by_fuzzy_name() {
    let base = std::env::temp_dir().join(format!("tango-fuzzy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("src/deep/er")).unwrap();
    std::fs::write(base.join("src/deep/er/handler.rs"), "x").unwrap();
    std::fs::write(base.join("hand.txt"), "x").unwrap();
    std::fs::write(base.join(".gitignore"), "ignored/\n").unwrap();
    std::fs::create_dir_all(base.join("ignored")).unwrap();
    std::fs::write(base.join("ignored/handout.rs"), "x").unwrap();
    let ok = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&base)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return; // no git on this machine
    }
    let mut app = App::new();
    app.serve_cwd = Some(base.clone());
    app.input = "look at @hand".chars().collect();
    app.cursor = app.input.len();
    app.refresh_popup();
    let items = app
        .popup
        .as_ref()
        .map(|p| p.items.clone())
        .unwrap_or_default();
    // the directory's own prefix match first, then the nested file; git-ignored files stay out
    assert_eq!(
        items,
        vec![
            "@hand.txt".to_string(),
            "@src/deep/er/handler.rs".to_string()
        ]
    );
    app.popup.as_mut().unwrap().sel = 1;
    app.accept_popup();
    assert_eq!(
        app.input.iter().collect::<String>(),
        "look at @src/deep/er/handler.rs"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn shift_tab_cycles_modes_without_a_dialog() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.mode = "ask".into();
    let ask = app.mode_color();
    let shift_tab = || crossterm::event::KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    let sent = |serve: &Serve, i: usize| -> Value { serde_json::from_str(&serve.sent[i]).unwrap() };
    // ask → plan: plan goes on over the permission mode, at once, no picker
    app.key(shift_tab(), &mut serve);
    assert!(app.picker.is_none(), "no dialog");
    assert_eq!(
        (
            sent(&serve, 0)["cmd"].as_str(),
            sent(&serve, 0)["on"].as_bool()
        ),
        (Some("set_plan"), Some(true))
    );
    assert!(app.plan_mode);
    assert_eq!(app.mode, "ask", "plan leaves the permission mode alone");
    assert_ne!(app.mode_color(), ask, "plan has its own accent");
    // plan → confirm: plan off, then the mode
    app.key(shift_tab(), &mut serve);
    assert_eq!(sent(&serve, 1)["on"], false);
    assert_eq!(
        (
            sent(&serve, 2)["cmd"].as_str(),
            sent(&serve, 2)["mode"].as_str()
        ),
        (Some("set_mode"), Some("confirm"))
    );
    assert!(!app.plan_mode);
    // confirm → readonly → ask: quick presses keep stepping before serve answers
    app.key(shift_tab(), &mut serve);
    app.key(shift_tab(), &mut serve);
    assert_eq!(sent(&serve, 3)["mode"], "readonly");
    assert_eq!(sent(&serve, 4)["mode"], "ask");
    assert_eq!(app.mode, "ask");
    assert_eq!(serve.sent.len(), 5);
    // auto is never stepped into; from auto the next press is plan
    app.mode = "auto".into();
    app.key(shift_tab(), &mut serve);
    assert_eq!(sent(&serve, 5)["cmd"], "set_plan");
    assert!(app.full_access.is_none(), "no full-access dialog either");
}

#[test]
fn a_refused_mode_switch_resyncs_from_serve() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.mode = "ask".into();
    app.plan_mode = true;
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
        &mut serve,
    );
    let set_mode: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    app.frame(
        json!({"type": "result", "id": set_mode["id"], "ok": false, "error": "nope"}),
        &mut serve,
    );
    let status: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(status["cmd"], "status");
    app.frame(
            json!({"type": "result", "id": status["id"], "ok": true, "data": {"mode": "ask", "plan": true}}),
            &mut serve,
        );
    assert_eq!((app.mode.as_str(), app.plan_mode), ("ask", true));
}
