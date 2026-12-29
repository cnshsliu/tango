/// two quick press/release pairs on the same spot = a double-click
fn dblclick(app: &mut App, row: u16, col: u16) {
    app.chat_press(row, col);
    app.chat_release(0, row, col);
    app.chat_press(row, col);
    app.chat_release(0, row, col);
}

use super::*;
use std::collections::BTreeSet;

/// Click the ⚙ task row showing `needle` (screen row), press + release on one cell.
fn click_task_row(app: &mut App, serve: &mut Serve, screen: &[String], needle: &str) {
    let y = screen
        .iter()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("row {needle} not on screen: {screen:#?}")) as u16;
    mouse(app, serve, MouseEventKind::Down(MouseButton::Left), 4, y);
    mouse(app, serve, MouseEventKind::Up(MouseButton::Left), 4, y);
}

/// Click the ⤢/⤡ button in a log window's top-right corner (the frame's last column).
fn click_task_expand(app: &mut App, serve: &mut Serve, screen: &[String]) {
    let y = screen
        .iter()
        .position(|l| l.contains('⤢') || l.contains('⤡'))
        .unwrap_or_else(|| panic!("no expand button on screen: {screen:#?}")) as u16;
    let x = screen[y as usize].chars().count() as u16;
    mouse(
        app,
        serve,
        MouseEventKind::Down(MouseButton::Left),
        x.saturating_sub(2),
        y,
    );
    mouse(
        app,
        serve,
        MouseEventKind::Up(MouseButton::Left),
        x.saturating_sub(2),
        y,
    );
}

fn manager_picker(serve: &mut Serve, app: &mut App, data: Value) {
    app.serve_cwd = Some("/w".into());
    app.run_slash("/resume", serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    let id = sent["id"].as_u64().unwrap();
    app.frame(
        json!({"type": "result", "id": id, "ok": true, "data": data}),
        serve,
    );
}

fn ctrl_key(app: &mut App, c: char, serve: &mut Serve) {
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL),
        serve,
    );
}

fn mouse(app: &mut App, serve: &mut Serve, kind: MouseEventKind, column: u16, row: u16) {
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }),
        serve,
    );
}

fn input_screen(app: &mut App, w: u16, h: u16) -> Vec<String> {
    use ratatui::{Terminal, backend::TestBackend};
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let b = t.backend().buffer();
    (0..h)
        .map(|y| (0..w).map(|x| b[(x, y)].symbol().to_string()).collect())
        .collect()
}

fn the_todo_manager_is_inside_the_input_box_and_carries_the_kept_ideas() {
    use ratatui::{Terminal, backend::TestBackend};
    let dir = std::env::temp_dir().join(format!("tango-todo-mgr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.notes_home = Some(dir.clone());
    app.run_slash("/todo 修登录 bug", &mut serve);
    app.run_slash("/todo 补测试", &mut serve);
    // the kept ideas come from serve; feed one back as its reply would
    app.someday_items = vec![(
        1,
        "id-keep-1".into(),
        "2026-12-11".into(),
        "有空清理快照".into(),
    )];
    app.run_slash("/todo", &mut serve);
    assert!(app.todo_manage, "bare /todo opens the manager");

    let mut t = Terminal::new(TestBackend::new(100, 26)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let top = app.manage_area;
    assert!(top.height >= 4 && top.width == 100 && top.x == 0, "{top:?}");
    assert_eq!(
        top.y + top.height,
        app.input_area.y,
        "the manager is the top of the input box"
    );
    assert!(app.modal_rect.is_none(), "no scrim, no centered dialog");
    assert!(
        app.todo_panel_area.height == 0,
        "the standing panel steps aside: {:?}",
        app.todo_panel_area
    );
    let rule: String = (0..100u16)
        .map(|x| t.backend().buffer()[(x, top.y)].symbol().to_string())
        .collect();
    let rule = rule.replace(' ', "");
    assert!(
        rule.contains("待办管理(2)"),
        "the title is on the rule: {rule}"
    );
    assert!(rule.contains("esc退出"), "and the keys are too: {rule}");
    // the box's last content row is the one the input's own rows begin on
    let rows: Vec<String> = ((top.y + 1)..(app.input_area.y + 1))
        .map(|y| {
            (0..100u16)
                .map(|x| t.backend().buffer()[(x, y)].symbol().to_string())
                .collect::<String>()
                .replace(' ', "")
        })
        .collect();
    let screen = rows.join("\n");
    assert!(
        screen.contains("修登录bug"),
        "the entries are inside: {screen}"
    );
    assert!(
        screen.contains("备查"),
        "the kept ideas follow under a section rule: {screen}"
    );
    assert!(screen.contains("有空清理快照"), "{screen}");
    assert!(
        screen.contains("[转待办]") && screen.contains("[删除]"),
        "with their buttons: {screen}"
    );
    // the buttons are hit targets: 转待办 moves the idea up and asks serve to remove it
    let up = app
        .todo_buttons
        .iter()
        .find(|(_, a)| matches!(a, TodoAction::SomedayUp(_)))
        .map(|(r, _)| *r)
        .expect("a 转待办 target");
    assert!(
        up.y > top.y && up.y <= app.input_area.y,
        "inside the box: {up:?} vs {:?}",
        app.input_area
    );
    app.handle(
        Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: up.x,
            row: up.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut serve,
    );
    let texts: Vec<String> = app
        .todos
        .iter()
        .map(|t| match &t.kind {
            TodoKind::Note { text, .. } => text.clone(),
            _ => String::new(),
        })
        .collect();
    assert!(
        texts.iter().any(|x| x == "有空清理快照"),
        "it became a to-do: {texts:?}"
    );
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["removeId"].as_str()),
        (Some("someday"), Some("id-keep-1")),
        "removed by id, not by number: {sent}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `/word` tokens in `text`: a slash followed by [a-z_-], at a token start
fn slash_words(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let b = text.as_bytes();
    for (i, _) in text.match_indices('/') {
        let start_ok = i == 0 || matches!(b[i - 1], b'`' | b' ' | b'(' | b'"' | b'|');
        let word: String = text[i + 1..]
            .chars()
            .take_while(|c| c.is_ascii_lowercase() || *c == '_' || *c == '-')
            .collect();
        if start_ok && !word.is_empty() {
            out.insert(format!("/{word}"));
        }
    }
    out
}

const SLASH_SOURCE: &str = include_str!("../slash.rs");

/// commands run_slash actually dispatches: its `"/x" | "/y" =>` match arms
fn handled_commands() -> BTreeSet<String> {
    SLASH_SOURCE
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("\"/") && l.contains("=>"))
        .flat_map(|l| slash_words(l.split("=>").next().unwrap()))
        .collect()
}

fn at_dir() -> std::path::PathBuf {
    let base = std::env::temp_dir().join(format!("tango-at-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("docs")).unwrap();
    std::fs::write(base.join("README.md"), "x").unwrap();
    std::fs::write(base.join("notes.md"), "x").unwrap();
    std::fs::write(base.join(".hidden"), "x").unwrap();
    base
}

/// the interface language is per thread: set one for a block, put the old one back
fn with_lang<R>(lang: crate::lang::Lang, f: impl FnOnce() -> R) -> R {
    let before = crate::lang::get();
    crate::lang::set(lang);
    let r = f();
    crate::lang::set(before);
    r
}

fn chat_lines(app: &App) -> String {
    app.lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn last_sent(serve: &Serve) -> Value {
    serde_json::from_str(serve.sent.last().unwrap()).unwrap()
}

/// an ISO timestamp a second ago, the shape serve writes
fn chrono_like_now() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let (days, t) = (now / 86400, now % 86400);
    let (y, mo, dd) = civil_from_days(days as i64);
    format!(
        "{y:04}-{mo:02}-{dd:02}T{:02}:{:02}:{:02}Z",
        t / 3600,
        t / 60 % 60,
        t % 60
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn bg_item(uid: &str, id: &str, kind: &str, title: &str, cwd: &str, status: &str) -> Value {
    json!({
        "uid": uid, "id": id, "kind": kind, "title": title, "cwd": cwd,
        "status": status, "startedAt": "2026-12-19T00:00:00Z",
        "logFile": format!("/tmp/{uid}.log"),
        "sessionId": Value::Null, "unread": false, "onComplete": "notify"
    })
}

fn bg_item_with_resource(
    uid: &str,
    id: &str,
    kind: &str,
    title: &str,
    cwd: &str,
    status: &str,
    resource_kind: &str,
) -> Value {
    json!({
        "uid": uid, "id": id, "kind": kind, "title": title, "cwd": cwd,
        "status": status, "startedAt": "2026-12-19T00:00:00Z",
        "logFile": format!("/tmp/{uid}.log"),
        "sessionId": Value::Null, "unread": false, "onComplete": "notify",
        "resourceKind": resource_kind
    })
}

fn live_finish(app: &mut App, serve: &mut Serve, uid: &str, resume: bool) {
    for (event, status) in [("started", "running"), ("finished", "done")] {
        let mut item = bg_item(uid, "p4", "process", "cargo test", "/w", status);
        item["onComplete"] = json!(if resume { "continue" } else { "notify" });
        app.frame(
            json!({"type":"background", "event":event, "item":item,
                "pendingReconcile":resume && event == "finished"}),
            serve,
        );
    }
}

fn bg_reconcile_count(serve: &Serve) -> usize {
    serve
        .sent
        .iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|v| v["cmd"] == "background_reconcile")
        .count()
}

fn bg_armed_app() -> App {
    let mut app = App::new();
    app.prompt_sent = true;
    app.background_user_prompted = true;
    app
}

fn diag_frame(file: &str, line: u64, severity: &str, message: &str) -> Value {
    json!({"type": "diagnostics", "file": file, "problems": [
        {"line": line, "col": 3, "severity": severity, "message": message, "code": "2322"}
    ]})
}

fn typed(app: &App) -> String {
    app.input.iter().collect()
}

fn type_str(app: &mut App, serve: &mut Serve, s: &str) {
    for ch in s.chars() {
        app.key(KeyCode::Char(ch).into(), serve);
    }
}

fn assert_card_above_answer(app: &App) {
    let card = app
        .lines
        .iter()
        .rposition(|l| l.text.starts_with("  ▏"))
        .unwrap();
    assert_eq!(
        Some(card + 1),
        app.last_prompt(),
        "card immediately precedes the user bubble"
    );
}

fn accept_on_suggest_panel_sends_and_retires() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.prompt_id = 7;
    app.stream = "?suggest 换个备份盘".into();
    app.commit_stream();
    app.frame(
        serde_json::json!({"type": "result", "id": 7, "ok": true}),
        &mut serve,
    );
    app.pick_choice(&mut serve, 0);
    let sent: Value = serde_json::from_str(
        &serve
            .sent
            .iter()
            .find(|s| s.contains("\"cmd\":\"prompt\""))
            .expect("the prompt went out"),
    )
    .unwrap();
    assert_eq!(sent["text"], "请执行这条建议：换个备份盘");
    assert!(app.todos.is_empty(), "accepted suggestion retires");
    assert!(app.choices.is_none());
}

/// The serve commands sent from inside each `"/x" | "/y" =>` arm of run_slash, with the
/// arm's heads — a textual scan, so a helper that sends (send_transfer, cd_to) is not seen.
fn arm_commands() -> Vec<(Vec<String>, Vec<String>)> {
    let body = SLASH_SOURCE;
    let mut arms: Vec<(Vec<String>, String)> = Vec::new();
    for line in body.lines() {
        let t = line.trim();
        if t.starts_with("\"/") && t.contains("=>") {
            let heads = t
                .split("=>")
                .next()
                .unwrap()
                .split('|')
                .map(|h| h.trim().trim_matches('"').to_string())
                .filter(|h| h.starts_with('/'))
                .collect();
            arms.push((heads, String::new()));
        } else if let Some((_, text)) = arms.last_mut() {
            text.push_str(t);
            text.push('\n');
        }
    }
    arms.into_iter()
        .map(|(heads, text)| {
            let mut cmds = Vec::new();
            let mut rest = text.as_str();
            while let Some(i) = rest.find("serve.command(") {
                rest = &rest[i + "serve.command(".len()..];
                // up to the call's closing paren: the name may sit on the next line
                let call = &rest[..rest.find(')').unwrap_or(rest.len())];
                if let Some(q) = call.find('"')
                    && let Some(end) = call[q + 1..].find('"')
                {
                    cmds.push(call[q + 1..q + 1 + end].to_string());
                }
            }
            (heads, cmds)
        })
        .collect()
}

// ---------- pasted images ----------

/// A unique existing .png path for paste tests (content is irrelevant to the TUI).
fn temp_image(tag: &str) -> String {
    let p = std::env::temp_dir().join(format!(
        "tango-img-{}-{}-{tag}.png",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::write(&p, b"fake-png-bytes").unwrap();
    p.display().to_string()
}

/// The screen's rows as plain strings (wide chars occupy two cells; the
/// second is a blank, so text checks strip spaces).
fn screen_rows(t: &mut ratatui::Terminal<ratatui::backend::TestBackend>) -> Vec<String> {
    let w = t.backend().buffer().area.width as usize;
    let h = t.backend().buffer().area.height as usize;
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| {
                    t.backend().buffer()[(x as u16, y as u16)]
                        .symbol()
                        .to_string()
                })
                .collect::<String>()
        })
        .collect()
}

// ---------- folded turns: header, run summary, three levels ----------

/// A tool call as serve narrates it once it has its result (a result without a seen
/// start appends its own row, as in a resumed session).
fn tool_done(app: &mut App, serve: &mut Serve, id: &str, name: &str, input: Value, ok: bool) {
    app.handle(
            Event::Server(
                0,
                json!({"type":"tool_result","call":{"id":id,"name":name,"input":input},"ms":5,"isError":!ok,"output":"out"}).into(),
            ),
            serve,
        );
}

/// The running turn ends after `secs`: turn_end records the length under the prompt.
fn turn_ends(app: &mut App, serve: &mut Serve, secs: u64) {
    app.turn_started = Some(std::time::Instant::now() - std::time::Duration::from_secs(secs));
    app.busy = true;
    app.handle(Event::Server(0, json!({"type":"turn_end"}).into()), serve);
    app.busy = false;
    app.turn_started = None;
}

fn texts(app: &App) -> Vec<String> {
    app.chat_lines().iter().map(|l| l.text.clone()).collect()
}

mod actions;
mod background;
mod bubbles;
mod choices;
mod commands;
mod completion;
mod folding;
mod goals;
mod history;
mod input;
mod models;
mod modes;
mod panels;
mod reconcile;
mod rendering;
mod selection;
mod sessions;
mod suggestions;
mod task_logs;
