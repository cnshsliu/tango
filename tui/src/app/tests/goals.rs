use super::*;

#[test]
fn accepting_a_discussion_syncs_the_restored_permission_and_model() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.discuss_on = true;
    app.mode = "readonly".into();
    app.model = "borrowed/model".into();
    app.effort = "low".into();
    app.efforts = vec!["low".into()];

    // Confirming is a prompt, not a /discuss off command. Serve therefore reports the
    // restored state in a notice before it starts the implementation turn.
    app.frame(
        json!({"type": "notice", "text": "discussion over", "discuss": false,
                "mode": "auto", "model": "home/model", "effort": "high",
                "efforts": ["low", "high"]}),
        &mut serve,
    );

    assert!(!app.discuss_on, "the discussion badge is gone");
    assert_eq!(app.mode, "auto", "accepting leaves read-only");
    assert_eq!(app.model, "home/model");
    assert_eq!(app.effort, "high");
    assert_eq!(app.efforts, vec!["low", "high"]);
    assert!(
        !app.status_spans(200)
            .iter()
            .any(|s| s.content.contains("discuss"))
    );
}

#[test]
fn flow_auto_effort_switch_and_resume() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    for cmd in ["/flow auto", "/flow auto effort"] {
        app.run_slash(cmd, &mut serve);
        let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        assert_eq!(sent["on"], cmd.trim_start_matches("/flow "));
        app.frame(
            json!({"type":"result","id":sent["id"],"ok":true,"data":{"on":true,"level":"auto"}}),
            &mut serve,
        );
        assert!(app.flow_auto && app.flow_on);
    }
    app.frame(
        json!({"type":"hello","protocol":1,"flow":true,"flowLevel":"auto"}),
        &mut serve,
    );
    let status = app.status_segments_text();
    assert!(
        status.contains("按难度") || status.contains("flow auto"),
        "{status}"
    );
    app.frame(json!({"type":"hello","protocol":1,"flow":true}), &mut serve);
    assert!(app.flow_on && !app.flow_auto);
    app.run_slash("/flow auto model", &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["on"], "auto model");
    app.frame(
        json!({"type":"result","id":sent["id"],"ok":true,"data":{"on":true,"level":"auto-model"}}),
        &mut serve,
    );
    assert!(app.flow_model && !app.flow_auto);
    app.frame(
        json!({"type":"hello","protocol":1,"flow":true,"flowLevel":"auto-model"}),
        &mut serve,
    );
    let status = app.status_segments_text();
    assert!(
        status.contains("按难度+模型") || status.contains("flow auto model"),
        "{status}"
    );
}

#[test]
fn flow_review_is_a_turn_and_the_switch_stays_immediate() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/flow on", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "flow");
    assert_eq!(sent["on"], "on");
    assert!(!app.busy);
    app.busy = true;
    app.run_slash("/flow off", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent["cmd"], "flow");
    assert_eq!(sent["on"], "off");
    app.run_slash("/flow review", &mut serve);
    assert_eq!(
        serve.sent.len(),
        2,
        "/flow review waits for the running turn"
    );
    assert_eq!(app.deferred, vec!["/flow review"]);
    app.busy = false;
    app.run_deferred(&mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    assert_eq!(sent["cmd"], "flow_review");
    assert!(app.busy);
    assert_eq!(app.prompt_id, sent["id"]);
}

#[test]
fn review_commands_send() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/review", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "review");
    assert!(app.busy, "a review runs as a turn");
    // a second review while the first runs waits for it, like any command that needs the
    // turn over — it goes out when the review ends
    app.run_slash("/security-review", &mut serve);
    assert_eq!(serve.sent.len(), 1);
    assert_eq!(app.deferred, vec!["/security-review"]);
    app.frame(
            json!({"type": "result", "id": app.prompt_id, "ok": true, "data": {"done": true, "reviewed": false}}),
            &mut serve,
        );
    let sent2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent2["cmd"], "security_review");
    assert!(app.deferred.is_empty());
}

#[test]
fn memory_and_remember_wire_up() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/remember 用户偏好中文", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "remember");
    assert_eq!(sent["text"], "用户偏好中文");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
            "data": {"remembered": "用户偏好中文", "path": "/h/AGENTS.md"}}),
        &mut serve,
    );
    assert!(app.lines.iter().any(|l| l.text.contains("已记住")));

    app.run_slash("/memory", &mut serve);
    let sent2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent2["cmd"], "memory");
    app.frame(
        json!({"type": "result", "id": sent2["id"], "ok": true,
            "data": {"text": "- 用户偏好中文\n", "path": "/h/AGENTS.md"}}),
        &mut serve,
    );
    let v = app.viewer.as_ref().unwrap();
    assert!(v.text.contains("用户偏好中文"));
}

#[test]
fn skills_command_opens_picker() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/skills", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "skills");
    app.frame(json!({"type": "result", "id": sent["id"], "ok": true,
            "data": {"skills": [
                {"name": "global-demo", "description": "全局演示", "path": "/h/skills/global-demo/SKILL.md", "scope": "global"},
                {"name": "proj-demo", "description": "项目", "path": "/w/.tango/skills/proj-demo/SKILL.md", "scope": "project"}
            ]}}), &mut serve);
    assert!(app.picker.as_ref().unwrap().kind == PickerKind::Skills);
    assert!(app.picker.as_ref().unwrap().items.len() == 2);
}

/// `tango -c` / /resume / /restart: serve's hello names the session's goal, and the badge
/// shows from it — and a hello without one (a new session) takes the old badge away
#[test]
fn a_resumed_sessions_goal_shows_its_badge_from_the_hello() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let hello = |goal: Option<&str>| {
        let mut h = json!({"type": "hello", "sessionId": "12345678-aaaa", "model": "mock/mock", "tools": []});
        if let Some(g) = goal {
            h["goal"] = json!(g);
        }
        h
    };
    app.frame(hello(Some("abc")), &mut serve);
    assert_eq!(app.goal_text.as_deref(), Some("abc"));
    assert!(
        app.status_spans(200)
            .iter()
            .any(|s| s.content.contains("●goal"))
    );
    app.frame(hello(None), &mut serve);
    assert!(
        app.goal_text.is_none(),
        "another session without a goal: no badge"
    );
}

/// /goal abc, then a prompt, then Ctrl+C mid-turn: the round stops, the ●goal badge stays
#[test]
fn ctrl_c_during_a_turn_keeps_the_goal_badge() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/goal abc", &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(json!({"type": "result", "id": sent["id"], "ok": true, "data": {"goal": "abc", "maxRounds": 20}}), &mut serve);
    let badge = |app: &mut App| {
        app.status_spans(200)
            .iter()
            .any(|s| s.content.contains("goal"))
    };
    assert!(badge(&mut app));
    // the new goal starts work at once: that turn is the one Ctrl+C interrupts
    assert!(app.busy, "/goal abc started a turn");
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        &mut serve,
    );
    let last: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(last["cmd"], "interrupt");
    assert!(
        app.goal_text.is_some() && badge(&mut app),
        "the goal outlives the interrupt"
    );
    // the interrupted turn's end, and the status refresh after it, keep it too
    app.frame(
        json!({"type": "result", "id": app.prompt_id, "ok": false, "error": "aborted"}),
        &mut serve,
    );
    assert!(badge(&mut app), "still there once the round has stopped");
}

#[test]
fn a_goal_set_during_a_turn_starts_work_when_the_turn_ends() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.run_slash("/goal 发布 0.3", &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        sent["cmd"], "goal",
        "setting a goal is a state op: it goes out at once"
    );
    app.frame(json!({"type": "result", "id": sent["id"], "ok": true, "data": {"goal": "发布 0.3", "maxRounds": 20}}), &mut serve);
    assert_eq!(serve.sent.len(), 1, "the running turn is not overwritten");
    assert_eq!(app.local_queue[0].label.as_deref(), Some("开始：发布 0.3"));
    app.busy = false;
    app.turn_over(&mut serve);
    let kick: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (kick["cmd"].as_str(), kick["display"].as_str()),
        (Some("prompt"), Some("开始：发布 0.3"))
    );
}

#[test]
fn goal_commands_wire_up() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/goal 完成示例", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "goal");
    assert_eq!(sent["text"], "完成示例");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
            "data": {"goal": "完成示例", "maxRounds": 5}}),
        &mut serve,
    );
    assert!(app.goal_text.is_some());
    let spans = app.status_spans(200);
    let text: String = spans.iter().map(|s| s.content.to_string()).collect();
    assert!(text.contains("goal"), "badge shows: {text}");
    // a new goal goes to work at once: one prompt, shown as "Go: <goal>"
    let kick: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(kick["cmd"], "prompt");
    assert!(
        kick["text"].as_str().unwrap().contains("完成示例"),
        "{kick}"
    );
    assert!(
        kick["text"].as_str().unwrap().contains("autopilot"),
        "{kick}"
    );
    assert_eq!(kick["display"], "开始：完成示例");
    assert!(app.busy);
    app.frame(
        json!({"type": "result", "id": kick["id"], "ok": true, "data": {}}),
        &mut serve,
    );
    // bare /goal, max N, pause and resume adjust it: none of them starts a turn
    for sub in ["", "max 3", "pause", "resume"] {
        app.run_slash(&format!("/goal {sub}").trim_end().to_string(), &mut serve);
        let q: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        app.frame(json!({"type": "result", "id": q["id"], "ok": true, "data": {"goal": "完成示例", "maxRounds": 3}}), &mut serve);
        let after: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        assert_eq!(after["cmd"], "goal", "/goal {sub} sends no prompt");
        assert!(!app.busy, "/goal {sub} starts no turn");
    }
    app.run_slash("/goal off", &mut serve);
    let sent2: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent2["text"], "off");
    app.frame(
        json!({"type": "result", "id": sent2["id"], "ok": true, "data": {"goal": null}}),
        &mut serve,
    );
    assert!(app.goal_text.is_none());
}

#[test]
fn loop_command_parses_interval_and_prompt() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/loop 10m 检查构建", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "loop");
    assert_eq!(sent["everySec"], 600);
    assert_eq!(sent["prompt"], "检查构建");
    app.run_slash("/loop off", &mut serve);
    let sent2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent2["off"], true);
}

#[test]
fn dialogs_take_the_terminal_width_with_a_small_margin() {
    // a wide screen is used: at least 100 columns where there is room, and never more
    // than the terminal less a margin; a narrow one gets everything it has
    assert_eq!(dialog_width(200), 176);
    assert_eq!(dialog_width(400), 376, "the margin stops growing");
    assert_eq!(dialog_width(120), 100);
    assert_eq!(dialog_width(90), 90, "under 100+margin: the whole terminal");
    assert_eq!(dialog_width(60), 60);
    assert_eq!(dialog_width(40), 40);
    // and the picker really is that wide
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/worktree", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    app.frame(json!({"type": "result", "id": sent["id"], "ok": true,
            "data": {"worktrees": [{"name": "exp1", "path": "/w/x", "branch": "tango/exp1", "dirty": 2, "createdAt": "t"}]}}), &mut serve);
    use ratatui::{Terminal, backend::TestBackend};
    let mut t = Terminal::new(TestBackend::new(200, 40)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let pop = app.picker_area;
    assert!(
        pop.width >= 100,
        "picker {} columns wide on a 200-column terminal",
        pop.width
    );
    assert_eq!(pop.x, (200 - pop.width) / 2, "centered");
}

#[test]
fn worktree_command_family() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/worktree", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "worktree_list");
    app.frame(json!({"type": "result", "id": sent["id"], "ok": true,
            "data": {"worktrees": [{"name": "exp1", "path": "/w/x", "branch": "tango/exp1", "dirty": 2, "createdAt": "t"}]}}), &mut serve);
    assert!(app.picker.as_ref().unwrap().kind == PickerKind::Worktree);
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut serve,
    );
    app.run_slash("/worktree new exp2", &mut serve);
    let sent2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent2["cmd"], "worktree_create");
    assert_eq!(sent2["name"], "exp2");
    app.run_slash("/worktree merge exp1", &mut serve);
    let sent3: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    assert_eq!(sent3["cmd"], "worktree_merge");
    app.run_slash("/worktree rm exp1", &mut serve);
    let sent4: Value = serde_json::from_str(&serve.sent[3]).unwrap();
    assert_eq!(sent4["cmd"], "worktree_remove");
    // bare subcommands print usage instead of silently listing worktrees
    let sent_before = serve.sent.len();
    app.run_slash("/worktree new", &mut serve);
    assert_eq!(serve.sent.len(), sent_before, "bare new sends nothing");
    assert!(
        app.lines
            .last()
            .is_some_and(|l| l.text.contains("用法：/worktree new")),
        "bare new prints its usage"
    );
    app.run_slash("/worktree rm", &mut serve);
    app.run_slash("/worktree merge", &mut serve);
    assert_eq!(serve.sent.len(), sent_before, "bare rm/merge send nothing");
    assert!(
        app.lines
            .last()
            .is_some_and(|l| l.text.contains("用法：/worktree merge"))
    );
}

#[test]
fn worktree_completes_its_subcommands_and_then_the_names_by_tab() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let tab = crossterm::event::KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    let down = crossterm::event::KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
    let enter = crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let input = |app: &App| app.input.iter().collect::<String>();
    with_lang(crate::lang::Lang::En, || {
        // `/worktree` + Tab: the subcommands, as a menu (never the list dialog, as /cd does)
        app.input = "/worktree".chars().collect();
        app.cursor = app.input.len();
        app.key(tab, &mut serve);
        let pop = app.popup.as_ref().expect("the subcommand menu");
        assert_eq!(pop.items, ["new", "merge", "rm", "remove"]);
        assert!(app.picker.is_none());
        // ↓ picks `merge`; Tab inserts it after the command
        app.key(down, &mut serve);
        app.key(tab, &mut serve);
        assert_eq!(input(&app), "/worktree merge ");
        // Tab again: the names — the list is read quietly (no picker), the menu opens on it
        app.key(tab, &mut serve);
        let list: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        assert_eq!(list["cmd"], "worktree_list");
        assert!(
            app.picker.is_none() && app.popup.is_none(),
            "nothing until the list is in"
        );
        app.frame(json!({"type": "result", "id": list["id"], "ok": true, "data": {"worktrees": [
                {"name": "exp1", "path": "/w/exp1", "branch": "tango/exp1", "dirty": 2, "createdAt": "t"},
                {"name": "fix-login", "path": "/w/fix-login", "branch": "tango/fix-login", "dirty": 0, "createdAt": "t"}
            ]}}), &mut serve);
        let pop = app.popup.as_ref().expect("the names, once the list is in");
        assert_eq!(pop.items, ["exp1", "fix-login"]);
        assert_eq!(
            pop.descs,
            ["tango/exp1 · 2 uncommitted", "tango/fix-login · clean"]
        );
        // Tab cycles the names in place: the subcommand in front stays
        app.key(tab, &mut serve);
        assert_eq!(input(&app), "/worktree merge exp1");
        app.key(tab, &mut serve);
        assert_eq!(input(&app), "/worktree merge fix-login");
        // Enter on the row runs the command
        app.key(enter, &mut serve);
        let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        assert_eq!(
            (sent["cmd"].as_str(), sent["name"].as_str()),
            (Some("worktree_merge"), Some("fix-login"))
        );
        // `new` takes a fresh name: Tab offers nothing and fetches nothing more
        let before = serve.sent.len();
        app.input = "/worktree new ".chars().collect();
        app.cursor = app.input.len();
        app.key(tab, &mut serve);
        assert!(app.popup.is_none());
        assert_eq!(serve.sent.len(), before);
        // a prefix narrows the names; Enter on the one row runs rm
        app.input = "/worktree rm exp".chars().collect();
        app.cursor = app.input.len();
        app.key(tab, &mut serve);
        assert_eq!(app.popup.as_ref().unwrap().items, ["exp1"]);
        let before = serve.sent.len();
        app.key(enter, &mut serve);
        let sent: Value = serde_json::from_str(&serve.sent[before]).unwrap();
        assert_eq!(
            (sent["cmd"].as_str(), sent["name"].as_str()),
            (Some("worktree_remove"), Some("exp1"))
        );
        // typing after the subcommand narrows the names as it goes (the list is cached)
        app.input = "/worktree rm e".chars().collect();
        app.cursor = app.input.len();
        app.key(
            crossterm::event::KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            &mut serve,
        );
        assert_eq!(input(&app), "/worktree rm ex");
        assert_eq!(
            app.popup.as_ref().expect("narrowed while typing").items,
            ["exp1"]
        );
        // nothing managed: no menu rather than an empty one
        let mut empty = App::new();
        empty.arg_worktrees_fetched = true;
        empty.input = "/worktree rm ".chars().collect();
        empty.cursor = empty.input.len();
        empty.key(tab, &mut serve);
        assert!(empty.popup.is_none());
    });
}

#[test]
fn creating_a_worktree_moves_the_session_into_it() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/worktree new exp2", &mut serve);
    let created: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(created["cmd"], "worktree_create");
    let path = "/Users/lucas/.tango/worktrees/exp2";
    app.frame(
        json!({"type": "result", "id": created["id"], "ok": true,
                "data": {"name": "exp2", "path": path, "branch": "tango/exp2", "createdAt": "t"}}),
        &mut serve,
    );
    // the session follows the new worktree, not the directory it was created from
    let cd: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(cd["cmd"], "cd");
    assert_eq!(cd["dir"], path);
    app.frame(
            json!({"type": "result", "id": cd["id"], "ok": true, "data": {"cwd": path, "branch": "tango/exp2"}}),
            &mut serve,
        );
    assert_eq!(app.serve_cwd.as_deref(), Some(std::path::Path::new(path)));
    assert_eq!(app.serve_branch, "tango/exp2");
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("worktree 已创建") || l.text.contains("worktree created"))
    );
}

#[test]
fn the_worktree_dialog_lists_columns_and_acts_on_the_highlighted_one() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    with_lang(crate::lang::Lang::En, || {
        app.serve_cwd = Some(std::path::PathBuf::from(
            "/Users/lucas/.tango/worktrees/on.cc/",
        ));
        app.run_slash("/worktree", &mut serve);
        let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
        let fresh = chrono_like_now();
        app.frame(json!({"type": "result", "id": sent["id"], "ok": true, "data": {"worktrees": [
                {"name": "exp1", "path": "/w/exp1", "branch": "tango/exp1", "dirty": 2, "createdAt": "2026-12-01T15:52:21.668Z"},
                {"name": "on.cc", "path": "/Users/lucas/.tango/worktrees/on.cc", "branch": "tango/on.cc", "dirty": 0, "createdAt": fresh},
                {"name": "gone", "path": "/w/gone", "branch": "tango/gone", "dirty": -1, "createdAt": "2026-12-01T15:52:21.668Z"}
            ]}}), &mut serve);
        let p = app.picker.as_ref().expect("the dialog");
        assert_eq!(p.kind, PickerKind::Worktree);
        assert!(p.filterable(), "type to filter");
        // the session's own worktree is the current row, selected
        assert_eq!(p.sel, 1);
        assert!(
            p.items[1].current && !p.items[0].current,
            "current is by path, trailing slash or not"
        );
        assert!(p.items[0].warn, "uncommitted changes mark the row");
        assert!(!p.items[2].warn, "unknown is not a warning");

        // the screen: columns on one row, the path and "you are here" beneath
        let mut t = Terminal::new(TestBackend::new(120, 40)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let rows: Vec<String> = (0..40)
            .map(|y| {
                (0..120)
                    .map(|x| t.backend().buffer()[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect();
        let on = rows
            .iter()
            .position(|r| r.contains("tango/on.cc") && r.contains("clean"))
            .expect("on.cc's row");
        assert!(
            rows[on].contains("on.cc ") && !rows[on].contains("you are here"),
            "the path row says it: {:?}",
            rows[on]
        );
        assert!(
            rows[on + 1].contains("worktrees/on.cc") && rows[on + 1].contains("you are here"),
            "{:?}",
            rows[on + 1]
        );
        let exp = rows.iter().position(|r| r.contains("tango/exp1")).unwrap();
        assert!(rows[exp].contains("2 uncommitted"), "{:?}", rows[exp]);
        let gone = rows.iter().position(|r| r.contains("tango/gone")).unwrap();
        assert!(rows[gone].contains("unknown"), "{:?}", rows[gone]);
        // the hint names the keys, and they are clickable buttons
        let hint = rows
            .iter()
            .find(|r| r.contains("m merge"))
            .expect("the hint");
        assert!(
            hint.contains("enter go there") && hint.contains("d remove") && hint.contains("n new"),
            "{hint}"
        );
        let keys: Vec<char> = app
            .hint_buttons
            .iter()
            .filter_map(|(_, k)| match k.code {
                KeyCode::Char(c) => Some(c),
                _ => None,
            })
            .collect();
        for c in ['m', 'd', 'n'] {
            assert!(keys.contains(&c), "{c} is a button: {keys:?}");
        }
        assert!(rows.iter().any(|r| r.contains("Search:")), "a filter line");

        // Esc closes it; m merges the highlighted one: the command is sent, the dialog closes
        let esc = crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        app.key(esc, &mut serve);
        assert!(app.picker.is_none());
        let list = |app: &mut App, serve: &mut Serve, rows: &str| {
            app.run_slash("/worktree", serve);
            let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
            let data: Value = serde_json::from_str(rows).unwrap();
            app.frame(
                json!({"type": "result", "id": sent["id"], "ok": true, "data": data}),
                serve,
            );
        };
        list(
            &mut app,
            &mut serve,
            r#"{"worktrees": [
                {"name": "exp1", "path": "/w/exp1", "branch": "tango/exp1", "dirty": 2, "createdAt": "2026-12-01T15:52:21.668Z"},
                {"name": "on.cc", "path": "/Users/lucas/.tango/worktrees/on.cc", "branch": "tango/on.cc", "dirty": 0, "createdAt": "2026-12-01T15:52:21.668Z"}
            ]}"#,
        );
        let m = crossterm::event::KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE);
        app.key(m, &mut serve);
        let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        assert_eq!(
            (sent["cmd"].as_str(), sent["name"].as_str()),
            (Some("worktree_merge"), Some("on.cc")),
            "the current row was selected"
        );
        assert!(app.picker.is_none());

        // reopened: d removes the row the pointer is on, after ↓ that is the next one
        app.run_slash("/worktree", &mut serve);
        let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        app.frame(json!({"type": "result", "id": sent["id"], "ok": true, "data": {"worktrees": [
                {"name": "exp1", "path": "/w/exp1", "branch": "tango/exp1", "dirty": 0, "createdAt": "2026-12-01T15:52:21.668Z"},
                {"name": "on.cc", "path": "/Users/lucas/.tango/worktrees/on.cc", "branch": "tango/on.cc", "dirty": 0, "createdAt": "2026-12-01T15:52:21.668Z"}
            ]}}), &mut serve);
        let d = crossterm::event::KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE);
        app.key(d, &mut serve);
        let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        assert_eq!(
            (sent["cmd"].as_str(), sent["name"].as_str()),
            (Some("worktree_remove"), Some("on.cc"))
        );

        // n: the dialog closes and `/worktree new ` sits in the input for the name
        app.run_slash("/worktree", &mut serve);
        let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        app.frame(json!({"type": "result", "id": sent["id"], "ok": true, "data": {"worktrees": [
                {"name": "exp1", "path": "/w/exp1", "branch": "tango/exp1", "dirty": 0, "createdAt": "2026-12-01T15:52:21.668Z"}
            ]}}), &mut serve);
        let n = crossterm::event::KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE);
        app.key(n, &mut serve);
        assert!(app.picker.is_none());
        assert_eq!(app.input.iter().collect::<String>(), "/worktree new ");
        // a letter that is not a key filters: `x` narrows to exp1
        app.run_slash("/worktree", &mut serve);
        let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        app.frame(json!({"type": "result", "id": sent["id"], "ok": true, "data": {"worktrees": [
                {"name": "exp1", "path": "/w/exp1", "branch": "tango/exp1", "dirty": 0, "createdAt": "2026-12-01T15:52:21.668Z"},
                {"name": "other", "path": "/w/other", "branch": "tango/other", "dirty": 0, "createdAt": "2026-12-01T15:52:21.668Z"}
            ]}}), &mut serve);
        let x = crossterm::event::KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        app.key(x, &mut serve);
        assert_eq!(app.picker.as_ref().unwrap().query, "x");
        assert_eq!(app.picker.as_ref().unwrap().filtered_items().len(), 1);
        // Enter goes there
        let enter = crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        app.key(enter, &mut serve);
        let cd: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
        assert_eq!(
            (cd["cmd"].as_str(), cd["dir"].as_str()),
            (Some("cd"), Some("/w/exp1"))
        );
        app.frame(json!({"type": "result", "id": cd["id"], "ok": true, "data": {"cwd": "/w/exp1", "branch": "tango/exp1"}}), &mut serve);
        assert_eq!(
            app.serve_cwd.as_deref(),
            Some(std::path::Path::new("/w/exp1"))
        );
    });
}

#[test]
fn goal_completion_notice_clears_the_cached_badge_without_a_status_reply() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.goal_text = Some("完成示例".into());
    app.frame(json!({"type":"notice","text":"✓ 目标完成：完成示例","goalCleared":true}), &mut serve);
    assert!(app.goal_text.is_none(), "server-confirmed completion must drop the ●goal badge");
}
