use super::*;

#[test]
fn mode_accents_are_distinct_and_plan_wins() {
    for theme in [Theme::dark(), Theme::light()] {
        let c = |m: &str, p| theme.mode_color(m, p);
        let all = [
            c("ask", false),
            c("auto", false),
            c("readonly", false),
            c("ask", true),
        ];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
        assert_eq!(c("auto", true), c("ask", true));
    }
    assert_ne!(Theme::dark().input_bg(), Theme::light().input_bg());
}

#[test]
fn input_block_pads_and_shows_the_footer_only_on_tall_terminals() {
    use ratatui::{Terminal, backend::TestBackend};

    let mut app = App::new();
    app.mode = "auto".into();
    app.model = "apikeyfan/claude-opus-5-5".into();
    app.serve_cwd = Some("/work/x".into());
    app.serve_branch = "tango/x".into();
    let text = |t: &Terminal<TestBackend>, y: u16| {
        let b = t.backend().buffer();
        (0..80).map(|x| b[(x, y)].symbol()).collect::<String>()
    };

    let mut tall = Terminal::new(TestBackend::new(80, 40)).unwrap();
    tall.draw(|f| app.draw(f)).unwrap();
    // rule + 1 text row + the bottom border — the mode/model live in the footer
    assert_eq!(app.input_area.height, 3);
    let top = app.input_area.y;
    assert_eq!(app.input_text_top(), top + 1);
    let footer = text(&tall, top + 3);
    assert!(footer.starts_with("/work/x:tango/x"), "footer: {footer}");
    assert!(
        footer.contains("auto") && footer.contains("claude-opus-5-5"),
        "footer buttons: {footer}"
    );
    let b = tall.backend().buffer();
    // the border is plain frame on the terminal's own background — the tint is interior
    // only, never the frame's; the mode colour lives in the footer, not on the box
    let frame_fg = b[(40, top + 2)].fg; // a dash of the bottom border
    assert_eq!(b[(0, top + 1)].fg, frame_fg);
    assert_ne!(
        b[(0, top + 1)].bg,
        app.theme.input_bg(),
        "no tint on the border"
    );
    assert_eq!(b[(40, top + 1)].bg, app.theme.input_bg());

    let mut short = Terminal::new(TestBackend::new(80, 20)).unwrap();
    short.draw(|f| app.draw(f)).unwrap();
    assert_eq!(app.input_area.height, 3, "same block on short terminals");
    assert_eq!(app.input_area.y + 3 + 1, 20, "no footer under 24 rows");
}

#[test]
fn plan_command_toggles_and_shows_badge() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/plan", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "set_plan");
    assert_eq!(sent["on"], true);
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"plan": true}}),
        &mut serve,
    );
    assert!(app.plan_mode);
    let text: String = app
        .mode_model_spans(80)
        .0
        .iter()
        .map(|s| s.content.to_string())
        .collect();
    assert!(
        text.starts_with("plan · "),
        "footer shows plan mode: {text}"
    );
    app.run_slash("/plan", &mut serve);
    let sent2: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(sent2["on"], false);
}

#[test]
fn effort_command_sets_level() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/effort high", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "set_effort");
    assert_eq!(sent["level"], "high");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"effort": "high"}}),
        &mut serve,
    );
    assert!(app.lines.iter().any(|l| l.text.contains("high")));
}

#[test]
fn effort_completion_offers_what_the_current_model_takes() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // until serve has said otherwise: the commonest levels, so the old "h → high" still works
    app.clear_input();
    type_str(&mut app, &mut serve, "/effort h");
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(typed(&app), "/effort high");
    // GLM-5.4: low high max, high in use
    app.efforts = ["low", "high", "max"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    app.effort = "high".into();
    app.clear_input();
    type_str(&mut app, &mut serve, "/effort ");
    let pop = app.popup.as_ref().unwrap();
    assert_eq!(pop.items, vec!["low", "high (当前)", "max", "off"]);
    assert_eq!(
        pop.descs,
        vec![
            "轻度推理",
            "增强推理",
            "最深推理",
            "不发参数 · 用服务商的默认"
        ]
    );
    // a level this model does not take is not offered
    app.clear_input();
    type_str(&mut app, &mut serve, "/effort me");
    assert!(app.popup.is_none(), "medium is not a level of GLM-5.4");
    // (a lone "x" still fuzzy-matches "max": the subsequence rule every picker has)
    app.clear_input();
    type_str(&mut app, &mut serve, "/effort ul");
    assert!(app.popup.is_none(), "ultra is not one either");
    app.clear_input();
    type_str(&mut app, &mut serve, "/effort ma");
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(typed(&app), "/effort max");
    // a model with nothing to choose: off is all there is
    app.efforts = vec![];
    app.clear_input();
    type_str(&mut app, &mut serve, "/effort l");
    assert!(app.popup.is_none());
    app.clear_input();
    type_str(&mut app, &mut serve, "/effort o");
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(typed(&app), "/effort off");
}

#[test]
fn effort_tab_after_the_space_cycles_the_levels() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.efforts = ["low", "high", "max"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    app.arg_models = vec!["a/m1".into(), "a/m2".into(), "a/m3".into()];
    // the natural way: "/effort" Tab completes the command and opens its menu, each further
    // Tab is the next level, Shift+Tab the previous one, round and round
    type_str(&mut app, &mut serve, "/effort");
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(typed(&app), "/effort ");
    assert_eq!(
        app.popup.as_ref().map(|p| p.items.clone()),
        Some(vec![
            "low".to_string(),
            "high".to_string(),
            "max".to_string(),
            "off (当前)".to_string()
        ])
    );
    for want in ["low", "high", "max", "off", "low"] {
        app.key(KeyCode::Tab.into(), &mut serve);
        assert_eq!(typed(&app), format!("/effort {want}"));
    }
    app.key(KeyCode::BackTab.into(), &mut serve);
    assert_eq!(typed(&app), "/effort off", "Shift+Tab goes back");
    // the same for /model's argument
    app.clear_input();
    type_str(&mut app, &mut serve, "/model");
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(typed(&app), "/model ");
    app.key(KeyCode::Tab.into(), &mut serve);
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(typed(&app), "/model a/m2");
    // Esc closes the menu; Tab on the same input opens it again, and the next Tab cycles
    app.key(KeyCode::Esc.into(), &mut serve);
    assert!(app.popup.is_none());
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(
        typed(&app),
        "/model a/m2",
        "opening the menu inserts nothing"
    );
    assert!(
        app.popup
            .as_ref()
            .is_some_and(|p| p.items.len() == 3 && !p.cycling),
        "the whole menu, with what is typed highlighted"
    );
    // the next Tab keeps that row (it is the selected one), the one after moves on
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(typed(&app), "/model a/m2");
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(typed(&app), "/model a/m3");
    // Enter right after completing "/effort" is the bare command: the menu's first row is
    // only a suggestion until it is chosen
    app.clear_input();
    type_str(&mut app, &mut serve, "/effort");
    app.key(KeyCode::Tab.into(), &mut serve);
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "status");
    // …but once a row was moved to, Enter runs it
    app.clear_input();
    type_str(&mut app, &mut serve, "/effort ");
    app.key(KeyCode::Down.into(), &mut serve);
    app.key(KeyCode::Down.into(), &mut serve);
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["level"].as_str()),
        (Some("set_effort"), Some("max"))
    );
}

#[test]
fn language_hello_applies_the_setting_unless_the_flag_pinned_this_run() {
    use crate::lang::{Lang, Language};
    let mut app = App::new();
    let mut serve = Serve::mock();
    // until serve says otherwise: what auto picks (Chinese, in the tests)
    assert_eq!(app.language, Language::Auto);
    assert_eq!(exit_hint(), "再按一次 Ctrl+C 退出");
    assert_eq!(
        app.choice_title(),
        "❓ Tango 在等你选择",
        "no prompt yet: the interface's language"
    );
    app.frame(
        json!({"type": "hello", "language": "en", "model": "m/a", "mode": "ask"}),
        &mut serve,
    );
    assert_eq!((app.language, app.language_pinned), (Language::En, false));
    assert_eq!(exit_hint(), "Press Ctrl+C again to exit");
    assert_eq!(app.choice_title(), "❓ Tango is waiting for your choice");
    assert_eq!(App::tip_for(37), TIPS[1].1);
    let effort = slash_pairs()
        .into_iter()
        .find(|(c, _)| *c == "/effort [档位|off]");
    assert!(
        effort.is_some_and(|(_, d)| d.starts_with("Show or set the reasoning effort")),
        "{effort:?}"
    );
    // --language (launch set it before hello): the setting is not shown
    let mut pinned = App::new();
    pinned.language_pinned = true;
    pinned.language = Language::En;
    with_lang(Lang::En, || {
        pinned.frame(json!({"type": "hello", "language": "zh"}), &mut serve)
    });
    assert_eq!(
        (pinned.language, pinned.language_pinned),
        (Language::En, true)
    );
    // the setting auto: the environment decides, which the tests cannot (they are Chinese)
    let mut auto = App::new();
    with_lang(Lang::En, || {
        auto.frame(json!({"type": "hello", "language": "auto"}), &mut serve)
    });
    assert_eq!(auto.language, Language::Auto);
    assert_eq!(
        exit_hint(),
        "Press Ctrl+C again to exit",
        "auto keeps what the environment told this thread"
    );
    crate::lang::set(Lang::Zh);
}

#[test]
fn pickers_share_hover_number_and_click_outside() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    // the language picker is a plain list (no query line): hover + instant numbers apply
    app.run_slash("/language", &mut serve);
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    assert_eq!(app.picker.as_ref().unwrap().sel, 0);
    // hover lights the row under the mouse
    let pop = app.picker_area;
    let row2 = pop.y + 1 + 2; // third item (en), no query row
    mouse(&mut app, &mut serve, MouseEventKind::Moved, pop.x + 3, row2);
    assert_eq!(app.picker.as_ref().unwrap().sel, 2, "hover selects");
    // a click outside closes it (the unified dropdown rule)
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        1,
        1,
    );
    assert!(app.picker.is_none(), "click outside closes");
    // reopen: an instant number key picks at once (3 = en)
    app.run_slash("/language", &mut serve);
    app.key(KeyCode::Char('3').into(), &mut serve);
    assert!(app.picker.is_none(), "the number picked and closed");
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["language"].as_str()),
        (Some("set_language"), Some("en"))
    );
    // a filterable picker (model) keeps digits as typing, not instant picks
    app.run_slash("/theme", &mut serve);
    assert!(
        app.picker.as_ref().is_some_and(|p| !p.filterable()),
        "theme is a plain list too"
    );
}

#[test]
fn language_command_saves_the_setting_and_switches_at_once() {
    use crate::lang::Language;
    let mut app = App::new();
    let mut serve = Serve::mock();
    // bare: the picker, the setting's row marked
    app.run_slash("/language", &mut serve);
    let p = app.picker.as_ref().unwrap();
    assert!(p.kind == PickerKind::Language);
    let rows: Vec<(&str, &str, bool)> = p
        .items
        .iter()
        .map(|i| (i.id.as_str(), i.label.as_str(), i.current))
        .collect();
    assert_eq!(
        rows,
        vec![
            ("auto", "自动", true),
            ("zh", "中文", false),
            ("en", "English", false)
        ]
    );
    // Enter on a row is /language <that row>
    app.key(KeyCode::Down.into(), &mut serve);
    app.key(KeyCode::Down.into(), &mut serve);
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent = last_sent(&serve);
    assert_eq!(
        (sent["cmd"].as_str(), sent["language"].as_str()),
        (Some("set_language"), Some("en"))
    );
    assert!(app.picker.is_none(), "the picker closed on Enter");
    // serve's answer switches this run too, and says so in the new language
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"language": "en"}}),
        &mut serve,
    );
    assert_eq!((app.language, app.language_pinned), (Language::En, false));
    assert!(
        chat_lines(&app).contains("Language → English"),
        "{}",
        chat_lines(&app)
    );
    assert_eq!(exit_hint(), "Press Ctrl+C again to exit");
    // --language stops overriding once /language was used
    app.language_pinned = true;
    app.run_slash("/language en", &mut serve);
    let sent = last_sent(&serve);
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"language": "en"}}),
        &mut serve,
    );
    assert!(!app.language_pinned);
    // a locale is stored as its language
    app.run_slash("/language ZH_cn.UTF-8", &mut serve);
    let sent = last_sent(&serve);
    assert_eq!(sent["language"], "zh");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"language": "zh"}}),
        &mut serve,
    );
    assert_eq!(exit_hint(), "再按一次 Ctrl+C 退出");
    assert!(chat_lines(&app).contains("界面语言 → 中文"));
    // auto: what the environment picks, said in it
    app.run_slash("/language auto", &mut serve);
    let sent = last_sent(&serve);
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"language": "auto"}}),
        &mut serve,
    );
    assert!(chat_lines(&app).contains("界面语言 → auto · 当前 中文"));
    // not a language: the usage line, nothing sent
    let n = serve.sent.len();
    app.run_slash("/language french", &mut serve);
    assert_eq!(serve.sent.len(), n);
    assert!(chat_lines(&app).contains("用法：/language [zh|en|auto]"));
}

#[test]
fn language_every_surface_has_both_texts() {
    use crate::lang::Lang;
    // what was Chinese only before, and English only before, reads right in the other one
    assert_eq!(
        with_lang(Lang::En, || exit_hint()),
        "Press Ctrl+C again to exit"
    );
    assert_eq!(with_lang(Lang::Zh, || exit_hint()), "再按一次 Ctrl+C 退出");
    let en = with_lang(Lang::En, || slash_pairs());
    let zh = with_lang(Lang::Zh, || slash_pairs());
    assert_eq!(en.len(), zh.len());
    assert!(en.iter().any(|(c, d)| *c == "/quit" && *d == "Exit"));
    assert!(zh.iter().any(|(c, d)| *c == "/quit" && *d == "退出"));
    // a notice: 用法 in Chinese, usage in English
    let mut app = App::new();
    let mut serve = Serve::mock();
    with_lang(Lang::En, || app.run_slash("/add_dir", &mut serve));
    assert!(
        chat_lines(&app).contains("usage: /add_dir <dir>"),
        "{}",
        chat_lines(&app)
    );
    // the renamed commands are left out of the completion, in both languages
    for lang in [Lang::Zh, Lang::En] {
        crate::lang::set(lang);
        let mut app = App::new();
        app.input = "/sub".chars().collect();
        app.cursor = app.input.len();
        app.refresh_popup();
        let items: Vec<String> = app.popup.as_ref().unwrap().items.clone();
        assert!(
            items.contains(&"/subagent <task>".to_string()),
            "{lang:?}: {items:?}"
        );
        assert!(
            !items.contains(&"/subtask".to_string()),
            "{lang:?}: {items:?}"
        );
        // /handoff is the old name of /share: works, but not offered
        app.input = "/hand".chars().collect();
        app.cursor = app.input.len();
        app.refresh_popup();
        let items: Vec<String> = app
            .popup
            .as_ref()
            .map(|p| p.items.clone())
            .unwrap_or_default();
        assert!(
            !items.iter().any(|i| i.starts_with("/handoff")),
            "{lang:?}: {items:?}"
        );
        app.input = "/sha".chars().collect();
        app.cursor = app.input.len();
        app.refresh_popup();
        let items: Vec<String> = app.popup.as_ref().unwrap().items.clone();
        assert!(
            items.iter().any(|i| i.starts_with("/share")),
            "{lang:?}: {items:?}"
        );
    }
    crate::lang::set(Lang::Zh);
}

#[test]
fn effort_enter_runs_the_highlighted_level() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.efforts = ["low", "high", "max"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    // "/effort h" + Enter: "h" is no level, the highlighted row (high) is what runs
    type_str(&mut app, &mut serve, "/effort h");
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["level"].as_str()),
        (Some("set_effort"), Some("high"))
    );
    assert!(app.popup.is_none() && typed(&app).is_empty());
    // the open menu: ↓ ↓ from "low" lands on "max" (low, high, max, off), Enter sets it
    type_str(&mut app, &mut serve, "/effort ");
    app.key(KeyCode::Down.into(), &mut serve);
    app.key(KeyCode::Down.into(), &mut serve);
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["level"].as_str()),
        (Some("set_effort"), Some("max"))
    );
    // /mode too
    type_str(&mut app, &mut serve, "/mode re");
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["mode"].as_str()),
        (Some("set_mode"), Some("readonly"))
    );
    // a level typed in full with the menu closed runs as typed
    type_str(&mut app, &mut serve, "/effort low");
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["level"], "low");
}

#[test]
fn model_picker_sets_the_reasoning_level_with_the_arrows() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.model = "zhipu-plan/glm-5.4".into();
    app.effort = "high".into();
    app.remember_effort();
    // bare /model asks serve for the list; the answer carries each model's levels
    app.run_slash("/model", &mut serve);
    let asked: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    let models = json!({"type": "result", "id": asked["id"], "ok": true, "data": {"current": "zhipu-plan/glm-5.4", "models": [
        {"id": "zhipu-plan/glm-5.4", "platform": "zhipu-plan", "keyed": true, "contextWindow": 200000,
         "efforts": ["low", "high", "max"]},
        {"id": "apikeyfan/claude-opus-5-5", "platform": "apikeyfan", "keyed": true, "contextWindow": 200000,
         "efforts": ["low", "medium", "high", "xhigh", "max"]},
        {"id": "x/gemma", "platform": "x", "keyed": true, "contextWindow": 0, "efforts": []}
    ]}});
    app.frame(models, &mut serve);
    let shown = |app: &App, id: &str| {
        app.picker
            .as_ref()
            .unwrap()
            .effort_shown(id)
            .map(str::to_string)
    };
    // the level in use beside the current model, off beside the others, nothing on a switch-only model
    assert_eq!(shown(&app, "zhipu-plan/glm-5.4"), Some("high".into()));
    assert_eq!(shown(&app, "apikeyfan/claude-opus-5-5"), Some("off".into()));
    assert_eq!(shown(&app, "x/gemma"), None);
    // → on the current row: high → max, and stays at max; ← ← ← back to off
    app.key(KeyCode::Right.into(), &mut serve);
    assert_eq!(shown(&app, "zhipu-plan/glm-5.4"), Some("max".into()));
    app.key(KeyCode::Right.into(), &mut serve);
    assert_eq!(shown(&app, "zhipu-plan/glm-5.4"), Some("max".into()));
    for _ in 0..3 {
        app.key(KeyCode::Left.into(), &mut serve);
    }
    assert_eq!(shown(&app, "zhipu-plan/glm-5.4"), Some("off".into()));
    // ↓ to Claude: → from off is its first level, ×3 its third (that model's own list)
    app.key(KeyCode::Down.into(), &mut serve);
    for _ in 0..3 {
        app.key(KeyCode::Right.into(), &mut serve);
    }
    assert_eq!(
        shown(&app, "apikeyfan/claude-opus-5-5"),
        Some("high".into())
    );
    // ↓ to a model without levels: the arrows do nothing; Enter switches without an effort
    app.key(KeyCode::Down.into(), &mut serve);
    app.key(KeyCode::Right.into(), &mut serve);
    assert_eq!(shown(&app, "x/gemma"), None);
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["modelId"].as_str()),
        (Some("set_model"), Some("x/gemma"))
    );
    assert!(
        sent.get("effort").is_none(),
        "nothing chosen beside it: no effort field"
    );
}

#[test]
fn bang_prefix_runs_a_local_shell_command_not_a_prompt() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.input = "!echo hi".chars().collect();
    app.cursor = app.input.len();
    app.send_prompt(&mut serve);
    let sent: Value = serde_json::from_str(&serve.sent.last().unwrap()).unwrap();
    assert_eq!(sent["cmd"], "shell");
    assert_eq!(sent["command"], "echo hi");
    assert!(
        app.lines
            .iter()
            .any(|l| l.tone == Tone::User && l.text.contains("! echo hi"))
    );
    assert!(!app.busy, "a shell escape is not a model turn");
    assert!(app.input.is_empty(), "the input cleared");
    // the result shows the output
    app.frame(
        json!({"type":"result","id":sent["id"],"ok":true,"data":{"output":"hi\n","code":0}}),
        &mut serve,
    );
    assert!(
        app.lines.iter().any(|l| l.text.contains("hi")),
        "output shown"
    );
    // a lone ! sends nothing
    let n = serve.sent.len();
    app.input = "!".chars().collect();
    app.cursor = 1;
    app.send_prompt(&mut serve);
    assert_eq!(serve.sent.len(), n);
}

#[test]
fn model_command_takes_an_effort_and_a_session_only_flag() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    let last = |serve: &Serve| serde_json::from_str::<Value>(serve.sent.last().unwrap()).unwrap();
    // /model <model> <effort>: both ride along, saved as the default
    app.run_slash("/model glm54 high", &mut serve);
    let sent = last(&serve);
    assert_eq!(sent["cmd"], "set_model");
    assert_eq!(sent["modelId"], "glm54");
    assert_eq!(sent["effort"], "high");
    assert_eq!(sent["save"], true);
    // /model <model>: no effort (the model's default), still global
    app.run_slash("/model glm54", &mut serve);
    let sent = last(&serve);
    assert_eq!(sent["modelId"], "glm54");
    assert!(sent.get("effort").is_none(), "no effort arg");
    assert_eq!(sent["save"], true);
    // -s / --session: this session only, with or without an effort
    app.run_slash("/model -s glm54", &mut serve);
    let sent = last(&serve);
    assert_eq!(sent["modelId"], "glm54");
    assert_eq!(sent["save"], false);
    app.run_slash("/model glm54 max --session", &mut serve);
    let sent = last(&serve);
    assert_eq!(sent["modelId"], "glm54");
    assert_eq!(sent["effort"], "max");
    assert_eq!(sent["save"], false);
    // the reply says which it was
    app.frame(json!({"type":"result","id":sent["id"],"ok":true,"data":{"model":"zhipu-plan/glm-5.4","effort":"max","efforts":["low","high","max"],"saved":false}}), &mut serve);
    assert!(
        app.lines.iter().any(|l| l.text.contains("仅本会话")),
        "session-only noted"
    );
}

#[test]
fn model_picker_enter_switches_model_and_level_together_and_the_input_block_shows_it() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.model = "zhipu-plan/glm-5.4".into();
    app.efforts = ["low", "high", "max"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    // bare /model asks serve for the list; the answer carries each model's levels
    app.run_slash("/model", &mut serve);
    let asked: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(json!({"type": "result", "id": asked["id"], "ok": true, "data": {"current": "zhipu-plan/glm-5.4", "models": [
            {"id": "zhipu-plan/glm-5.4", "platform": "zhipu-plan", "keyed": true, "contextWindow": 200000,
             "efforts": ["low", "high", "max"]}
        ]}}), &mut serve);
    // → → from off: low, high
    for _ in 0..2 {
        app.key(KeyCode::Right.into(), &mut serve);
    }
    app.key(KeyCode::Enter.into(), &mut serve);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (
            sent["cmd"].as_str(),
            sent["modelId"].as_str(),
            sent["effort"].as_str()
        ),
        (Some("set_model"), Some("zhipu-plan/glm-5.4"), Some("high"))
    );
    assert!(app.picker.is_none());
    let info = |app: &App| {
        app.mode_model_spans(80)
            .0
            .iter()
            .map(|s| s.content.to_string())
            .collect::<String>()
    };
    assert!(
        !info(&app).contains("effort"),
        "still off until serve answers: {}",
        info(&app)
    );
    let answer =
        |data: Value| json!({"type": "result", "id": sent["id"], "ok": true, "data": data});
    app.frame(
        answer(
            json!({"model": "zhipu-plan/glm-5.4", "contextWindow": 200000,
                               "effort": "high", "efforts": ["low", "high", "max"]}),
        ),
        &mut serve,
    );
    assert_eq!(app.effort, "high");
    assert!(
        info(&app).ends_with("glm-5.4 zhipu-plan · high"),
        "{}",
        info(&app)
    );
    assert!(
        app.mode_model_spans(80).1.iter().any(|&(t, _)| t == 2),
        "the level is its own footer segment"
    );
    // kept for this model: the level is still there after an /effort round trip through serve
    app.run_slash("/effort max", &mut serve);
    let set: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(json!({"type": "result", "id": set["id"], "ok": true, "data": {"effort": "max", "efforts": ["low", "high", "max"]}}), &mut serve);
    assert!(info(&app).ends_with(" · max"), "{}", info(&app));
    // …and gone once it is off
    app.run_slash("/effort off", &mut serve);
    let off: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    app.frame(
        json!({"type": "result", "id": off["id"], "ok": true,
                         "data": {"effort": "off", "efforts": ["low", "high", "max"]}}),
        &mut serve,
    );
    assert!(app.effort_memory.is_empty());
    assert!(info(&app).ends_with("glm-5.4 zhipu-plan"), "{}", info(&app));
}

#[test]
fn effort_levels_follow_the_model_and_a_dropped_level_is_announced() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.effort = "medium".into();
    // switching to a model without "medium": serve turns it off and says which was dropped
    app.run_slash("/model mock/glm", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "set_model");
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true,
                   "data": {"model": "mock/glm", "contextWindow": 200, "effort": "off",
                            "efforts": ["low", "high", "max"], "effortDropped": "medium"}}),
        &mut serve,
    );
    assert_eq!(app.model, "mock/glm");
    assert_eq!(app.effort, "off");
    assert_eq!(app.efforts, vec!["low", "high", "max"]);
    let text = app
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("推理力度 medium 对 mock/glm 不适用，已关闭 · 可选 low · high · max · off"),
        "{text}"
    );
    // a level the model does not take: serve refuses it and the reason is shown
    app.run_slash("/effort medium", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["level"].as_str()),
        (Some("set_effort"), Some("medium"))
    );
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": false,
                   "error": "effort \"medium\": mock/glm takes low | high | max | off"}),
        &mut serve,
    );
    assert_eq!(app.effort, "off", "a refused level changes nothing");
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("takes low | high | max | off")),
        "{text}"
    );
    // bare /effort asks status: the level in use and what there is to pick
    app.run_slash("/effort", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[2]).unwrap();
    assert_eq!(sent["cmd"], "status");
    app.frame(
            json!({"type": "result", "id": sent["id"], "ok": true,
                   "data": {"model": "mock/glm", "mode": "ask", "effort": "max", "efforts": ["low", "high", "max"]}}),
            &mut serve,
        );
    assert_eq!(app.effort, "max");
    assert!(
        app.lines
            .iter()
            .any(|l| l.text == "推理力度：max · 可选 low · high · max · off")
    );
}

#[test]
fn a_done_verdict_at_the_end_of_a_sentence_retires_the_note_too() {
    let dir = std::env::temp_dir().join(format!("tango-done-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.notes_home = Some(dir.clone());
    app.run_slash("/todo 补登录的回归测试", &mut serve);
    app.run_slash("/todo 1", &mut serve);
    assert_eq!(
        app.working_todo.as_deref(),
        Some("补登录的回归测试"),
        "it is being worked"
    );
    // the verdict rides at the end of the model's sentence, with decoration around it
    app.stream = "登录用例已补上，跑过三轮 ?done".into();
    app.commit_stream();
    assert!(app.todos.is_empty(), "the note retired itself");
    let said: Vec<&str> = app.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(said.iter().any(|t| t.contains("待办完成")), "{said:?}");
    let kept: String = app
        .lines
        .iter()
        .map(|l| l.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        kept.contains("登录用例已补上"),
        "the sentence stays, the marker goes: {kept}"
    );
    assert!(!kept.contains("?done"), "{kept}");
    // a marker in the middle of a sentence is not a verdict
    let mut app2 = App::new();
    app2.notes_home = Some(dir.clone());
    app2.run_slash("/todo 再看一眼 CI", &mut serve);
    app2.run_slash("/todo 1", &mut serve);
    app2.stream = "这条我先不动，按 ?done 的规矩等真正完成再标记。".into();
    app2.commit_stream();
    assert_eq!(
        app2.todos.len(),
        1,
        "a mention retires nothing: {:?}",
        app2.todos
    );
    // and the file agrees with the list
    let mut again = App::new();
    again.notes_home = Some(dir.clone());
    again.load_notes();
    let key = app2.notes_key();
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("todos.json")).unwrap()).unwrap();
    let texts: Vec<String> = saved[key.as_str()]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|n| n["text"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        texts,
        vec!["再看一眼 CI".to_string()],
        "only the unfinished one is saved"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_slash_in_the_todo_manager_reaches_the_input_instead_of_acting_on_a_row() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/todo 修登录 bug", &mut serve);
    app.run_slash("/todo 补测试", &mut serve);
    assert!(!app.todo_manage, "recording does not open the manager");
    app.run_slash("/todo", &mut serve);
    assert!(app.todo_manage, "bare /todo opens it");
    assert_eq!(app.todos.len(), 2);
    // the dialog used to eat this: `d` deleted the selected row, nothing was typed
    for c in "/todo hide".chars() {
        app.key(KeyCode::Char(c).into(), &mut serve);
    }
    assert!(!app.todo_manage, "`/` stepped the dialog aside");
    assert_eq!(app.input.iter().collect::<String>(), "/todo hide");
    assert_eq!(app.todos.len(), 2, "no row was deleted on the way");
    app.key(KeyCode::Enter.into(), &mut serve);
    assert!(!app.todo_persist, "and the command ran");
}

#[test]
fn the_standing_panel_is_on_by_default_and_hide_is_remembered() {
    let dir = std::env::temp_dir().join(format!("tango-panel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // a new session: on, and the panel says how to stop it once there is something to see
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.notes_home = Some(dir.clone());
    assert!(app.todo_persist, "shown by default");
    app.run_slash("/todo 修登录 bug", &mut serve);
    let said: String = app
        .lines
        .iter()
        .map(|l| l.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        said.contains("/todo hide"),
        "the hint names the way out: {said}"
    );
    // it is not repeated on every entry
    app.run_slash("/todo 补测试", &mut serve);
    assert_eq!(
        app.lines
            .iter()
            .filter(|l| l.text.contains("/todo hide"))
            .count(),
        1,
        "said once per session"
    );

    // hide: off, and remembered
    app.run_slash("/todo hide", &mut serve);
    assert!(!app.todo_persist);
    let mut again = App::new();
    again.notes_home = Some(dir.clone());
    again.load_notes();
    assert!(!again.todo_persist, "the next window keeps it closed");

    // show again, remembered the other way
    let mut again2 = App::new();
    let mut serve2 = Serve::mock();
    again2.notes_home = Some(dir.clone());
    again2.load_notes();
    again2.run_slash("/todo show", &mut serve2);
    assert!(again2.todo_persist);
    let mut third = App::new();
    third.notes_home = Some(dir.clone());
    third.load_notes();
    assert!(third.todo_persist);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bare_todo_without_entries_shows_a_notice_without_opening() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/todo", &mut serve);
    assert!(!app.todo_manage);
    assert!(
        app.lines
            .iter()
            .any(|l| l.text.contains("暂无待办") || l.text.contains("No to-dos"))
    );

    app.someday_items = vec![(1, "id".into(), "2026-01-01".into(), "later".into())];
    app.run_slash("/todo", &mut serve);
    assert!(app.todo_manage, "kept ideas remain accessible");
}

#[test]
fn deleting_the_last_todo_closes_the_manager() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/todo 唯一待办", &mut serve);
    app.todo_manage = true;
    assert_eq!(app.todos.len(), 1);

    app.todo_action(&mut serve, TodoAction::Drop(0));

    assert!(app.todos.is_empty());
    assert!(
        !app.todo_manage,
        "the empty manager should close after its last row is deleted"
    );
}

#[test]
fn todo_by_number_goes_and_does_that_one() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/todo 修登录 bug", &mut serve);
    app.run_slash("/todo 补一条测试", &mut serve);
    assert_eq!(app.todos.len(), 2);
    app.run_slash("/todo 2", &mut serve);
    let sent: Vec<Value> = serve
        .sent
        .iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|v| v["cmd"] == "prompt")
        .collect();
    let last = sent.last().unwrap();
    let text = last["text"].as_str().unwrap();
    assert!(
        text.contains("补一条测试"),
        "the second entry went out: {text}"
    );
    assert!(!text.contains("修登录 bug"), "and not the first: {text}");
    assert!(
        text.contains("?done"),
        "it is worked as a to-do task: {text}"
    );
    assert_eq!(
        last["display"].as_str(),
        Some("补一条测试"),
        "the chat shows the note alone"
    );
    // out of range says so and sends nothing
    let before = serve.sent.len();
    app.run_slash("/todo 9", &mut serve);
    assert_eq!(
        serve.sent.len(),
        before,
        "no prompt for a row that is not there"
    );
    assert!(
        app.lines.last().unwrap().text.contains("第 9 条"),
        "{:?}",
        app.lines.last().unwrap().text
    );
}

#[test]
fn todo_number_with_supplement_works_the_original_note_once() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.todos = vec![TodoItem::note("first"), TodoItem::note("补登录测试")];
    app.run_slash("/todo 2   只跑 login  tests\n不要推送  ", &mut serve);
    assert_eq!(app.todos.len(), 2);
    assert_eq!(app.todo_sel, 1);
    assert_eq!(app.working_todo.as_deref(), Some("补登录测试"));
    assert_eq!(app.todos[1].kind, TodoItem::note("补登录测试").kind);
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    let display = sent["display"].as_str().unwrap();
    assert!(display.starts_with("补登录测试"));
    assert!(display.ends_with("只跑 login  tests\n不要推送"));
    assert!(!display.contains("?done"));
    let prompt = sent["text"].as_str().unwrap();
    assert!(prompt.starts_with(display) && prompt.contains("?done"));
    let screen = input_screen(&mut app, 90, 20).join("\n");
    assert!(screen.contains("login") && !screen.contains("?done"));
    app.stream = "已完成 ?done".into();
    app.commit_stream();
    assert_eq!(app.todos.len(), 1);
    assert_eq!(app.todos[0].kind, TodoItem::note("first").kind);
}

#[test]
fn todo_number_with_supplement_checks_the_number_before_dispatch() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.todos.push(TodoItem::note("first"));
    for command in [
        "/todo 0 skip",
        "/todo 2\tskip",
        "/todo 99999999999999999999999 skip",
    ] {
        app.run_slash(command, &mut serve);
        assert_eq!(app.todos.len(), 1);
        assert!(serve.sent.is_empty());
    }
    app.run_slash("/todo 2FA login", &mut serve);
    assert_eq!(app.todos[1].kind, TodoItem::note("2FA login").kind);
}

#[test]
fn todo_number_with_supplement_keeps_queued_work_distinct() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.todos = vec![TodoItem::note("first"), TodoItem::note("second")];
    app.run_slash("/todo 1", &mut serve);
    app.busy = true;
    app.run_slash("/todo 2 only locally", &mut serve);
    assert_eq!(app.local_queue.len(), 1);
    assert!(
        app.local_queue[0]
            .label
            .as_deref()
            .unwrap()
            .contains("only locally")
    );
    app.stream = "ok ?done".into();
    app.commit_stream();
    assert_eq!(app.todos[0].kind, TodoItem::note("second").kind);
    app.busy = false;
    app.turn_over(&mut serve);
    assert_eq!(app.working_todo.as_deref(), Some("second"));
    app.stream = "ok ?done".into();
    app.commit_stream();
    assert!(app.todos.is_empty());
}

#[test]
fn todo_show_keeps_the_list_and_the_kept_ideas_above_the_input() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/todo 修登录 bug", &mut serve);
    app.run_slash("/todo show", &mut serve);
    assert!(app.todo_persist);
    app.todo_manage = false; // `/todo <text>` also opened the dialog: this test is about the panel
    let ask: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(ask["cmd"], "someday", "the kept ideas come along");
    app.frame(
            json!({"type": "result", "id": ask["id"], "ok": true, "data":
                   {"items": [{"n": 1, "createdAt": "2026-12-11T00:00:00Z", "text": "把 CI 换成 matrix", "cwd": "/w/tango"}]}}),
            &mut serve,
        );
    let mut term = Terminal::new(TestBackend::new(100, 26)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let screen: Vec<String> = (0..26)
        .map(|y| {
            (0..100)
                .map(|x| term.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
        })
        .collect();
    let joined = screen.join("\n");
    assert!(joined.contains("待办·备查"), "{screen:?}");
    assert!(
        joined.contains("修登录bug"),
        "the to-do is shown: {screen:?}"
    );
    assert!(joined.contains("matrix"), "the kept idea too: {screen:?}");
    // it is a layout row, not a cover: the chat ends where the panel begins
    assert!(app.todo_panel_area.height >= 3, "{:?}", app.todo_panel_area);
    assert_eq!(
        app.chat_area.y + app.chat_area.height,
        app.todo_panel_area.y
    );
    // and it stays out of the way of typing: no modal, the input keeps its rows
    assert!(app.modal_rect.is_none());
    app.run_slash("/todo hide", &mut serve);
    assert!(!app.todo_persist);
    term.draw(|f| app.draw(f)).unwrap();
    assert_eq!(
        app.todo_panel_area.height, 0,
        "the rows go back to the chat"
    );
}

#[test]
fn bare_discuss_invites_the_topic_and_fills_the_input() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/discuss", &mut serve);
    let said = app.lines.last().unwrap().text.clone();
    assert!(
        said.contains("先讨论") || said.contains("discuss"),
        "{said}"
    );
    assert_eq!(app.input.iter().collect::<String>(), "/discuss ");
    assert_eq!(app.cursor, 9, "the cursor waits after the space");
    assert!(
        serve.sent.is_empty(),
        "nothing goes out until the topic is typed"
    );

    // the quick replies' 先讨论 row does exactly the same
    let mut app2 = App::new();
    let mut serve2 = Serve::mock();
    app2.open_quick_picker();
    let i = app2
        .choices
        .as_ref()
        .unwrap()
        .options
        .iter()
        .position(|o| o.act == Some(QuickAct::Discuss))
        .expect("a discuss row in the next-step panel");
    app2.pick_choice(&mut serve2, i);
    assert_eq!(app2.input.iter().collect::<String>(), "/discuss ");
    assert!(serve2.sent.is_empty(), "picking it sends no prompt");
}

#[test]
fn a_discuss_topic_switches_the_badge_on_and_off_with_serve() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/discuss 先讲清楚要改哪几处", &mut serve);
    let on: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(
        (on["cmd"].as_str(), on["on"].as_str(), on["text"].as_str()),
        (Some("discuss"), Some("on"), Some("先讲清楚要改哪几处")),
        "the switch goes first, and the words ride with it for serve to read a model out of them"
    );
    assert_eq!(
        serve.sent.len(),
        1,
        "the topic waits until the discussion is actually open"
    );
    app.frame(
        json!({"type": "result", "id": on["id"], "ok": true, "data": {
            "on": true, "mode": "readonly", "topic": "先讲清楚要改哪几处"
        }}),
        &mut serve,
    );
    assert!(app.discuss_on);
    assert_eq!(app.mode, "readonly", "the chip follows what serve did");
    let prompt: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    assert_eq!(
        (prompt["cmd"].as_str(), prompt["text"].as_str()),
        (Some("prompt"), Some("先讲清楚要改哪几处")),
        "then the person's own words, not the brief"
    );
    let segs: String = app
        .status_spans(200)
        .iter()
        .map(|s| s.content.to_string())
        .collect();
    assert!(segs.contains("discuss"), "{segs}");

    // a resumed session says so from its hello, before anything is typed
    let mut app2 = App::new();
    let mut serve2 = Serve::mock();
    app2.frame(json!({"type": "hello", "protocol": 1, "model": "borrowed/model", "modelBefore": "home/model", "effort": "low", "effortBefore": "high", "efforts": ["low"], "discuss": true, "flow": true}), &mut serve2);
    assert!(app2.discuss_on && app2.flow_on);
    assert_eq!(app2.model, "borrowed/model");
    assert_eq!(app2.discuss_model_before.as_deref(), Some("home/model"));
    assert_eq!(app2.discuss_effort_before.as_deref(), Some("high"));
    assert_eq!(app2.effort, "low");
    assert_eq!(app2.efforts, vec!["low"]);
    let resumed_status: String = app2
        .status_spans(200)
        .iter()
        .map(|s| s.content.to_string())
        .collect();
    assert!(
        resumed_status.contains("borrowed/model") && resumed_status.contains("home/model"),
        "resume status explains the borrowed route: {resumed_status}"
    );
    let segs: String = app2
        .status_spans(200)
        .iter()
        .map(|s| s.content.to_string())
        .collect();
    assert!(segs.contains("discuss") && segs.contains("flow"), "{segs}");

    // /discuss off returns the original model and effort in its result
    app.run_slash("/discuss off", &mut serve);
    let off: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (off["cmd"].as_str(), off["on"].as_str()),
        (Some("discuss"), Some("off"))
    );
    app.frame(
            json!({"type": "result", "id": off["id"], "ok": true, "data": {"on": false, "mode": "ask", "model": "p/gpt", "modelBack": "p/gpt", "effort": "high", "efforts": ["high", "max"]}}),
            &mut serve,
        );
    assert!(!app.discuss_on);
    assert_eq!(app.model, "p/gpt");
    assert_eq!(
        app.effort, "high",
        "the original model's effort is restored"
    );
    assert_eq!(app.efforts, vec!["high", "max"]);
    assert!(
        !app.status_spans(200)
            .iter()
            .any(|s| s.content.contains("discuss"))
    );
}
