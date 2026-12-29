use super::*;

#[test]
fn adjacent_bubble_top_border_renders_as_top() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let long = "请执行这条建议：这可以写成一篇问陈国基的评论，主线是「正日政府做什么，原址留什么」。动笔前先按 SOP 补核汶川纪念馆、防灾减灾日、克拉玛依遇难人数、上海胶州路这几项我凭记忆写的事实。";
    app.push_user("短消息");
    app.push_user(long);
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    // find the screen row of the second bubble's first text row; the row
    // above must be a TOP border (╭…╮), not the bottom glyphs
    let rows: Vec<String> = (0..30)
        .map(|y| {
            terminal.backend().buffer().content[y * 120..(y + 1) * 120]
                .iter()
                .map(|c| c.symbol().to_string())
                .collect::<String>()
        })
        .collect();
    let text_y = rows
        .iter()
        .position(|r| r.replace(' ', "").contains("请执行这条建议"))
        .expect("second bubble text on screen");
    let above = &rows[text_y - 1];
    assert!(above.contains('╭'), "top border above the text: {above:?}");
    assert!(
        !above.contains('╰'),
        "no bottom corner on the top border: {above:?}"
    );
    // and every bubble still closes
    let bottom = &rows[text_y + 2];
    assert!(
        bottom.contains('╰'),
        "bottom border closes the frame: {bottom:?}"
    );
}

#[test]
fn choice_panel_has_an_explain_row_that_asks_without_retiring() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.stream = "怎么处理？?choice\n1. 直接改\n2. 先看测试".into();
    app.commit_stream();
    {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }
    // the panel carries one extra built-in row beyond the model's options
    let explain_idx = app.choices.as_ref().unwrap().options.len();
    assert_eq!(
        app.choice_rows.len(),
        explain_idx + 1,
        "explain row rendered"
    );
    // picking it sends an explanation request and re-arms nothing yet…
    app.pick_choice(&mut serve, explain_idx);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "prompt");
    let text = sent["text"].as_str().unwrap().to_string();
    assert!(text.contains("解释"), "{text}");
    assert!(
        text.contains("?choice"),
        "the model is asked to re-present the block: {text}"
    );
    // …and the choice stays parked in todo for the re-armed panel
    assert_eq!(app.todos.len(), 1, "the ask is not answered by explaining");
}

/// Every "add to the running turn" path is a steer: merge-all sends one steer with the whole
/// queue in order (the turn restarts once), and when serve finds no prompt to steer, the
/// words go back to the front of the queue — and out at once when nothing runs
#[test]
fn merging_the_queue_is_one_steer_and_a_refused_steer_puts_the_prompts_back() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.local_queue = ["一", "二", "三"].map(QueuedPrompt::text_only).to_vec();
    app.queue_action(&mut serve, QueueAction::SupplementAll);
    assert_eq!(serve.sent.len(), 1, "one steer, not three");
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["text"].as_str()),
        (Some("steer"), Some("一\n\n二\n\n三"))
    );
    assert!(app.local_queue.is_empty());
    // the turn was an auto-started one: serve refuses, the three wait again, first in line
    app.local_queue = vec![QueuedPrompt::text_only("四")];
    app.frame(
        json!({"type": "result", "id": sent["id"], "ok": true, "data": {"steered": false}}),
        &mut serve,
    );
    assert_eq!(
        app.local_queue,
        ["一", "二", "三", "四"]
            .map(QueuedPrompt::text_only)
            .to_vec()
    );
    assert_eq!(
        serve.sent.len(),
        1,
        "a turn still runs: nothing is sent over it"
    );
    // Alt+Enter steers too; when the turn has just ended the words go out as a prompt
    app.local_queue.clear();
    app.input = "补一句".chars().collect();
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
        &mut serve,
    );
    let steer: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(steer["cmd"], "steer");
    app.busy = false;
    app.frame(
        json!({"type": "result", "id": steer["id"], "ok": true, "data": {"steered": false}}),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(serve.sent.last().unwrap()).unwrap();
    assert_eq!(
        (sent["cmd"].as_str(), sent["text"].as_str()),
        (Some("prompt"), Some("补一句"))
    );
    assert!(app.local_queue.is_empty() && app.busy);
}

#[test]
fn alt_enter_steers_a_running_turn_before_newline_eats_it() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    app.input = "补充说明".chars().collect();
    app.key(
        crossterm::event::KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::ALT,
            crossterm::event::KeyEventKind::Press,
        ),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap_or(json!(null));
    assert_eq!(
        sent["cmd"], "steer",
        "alt+enter while busy must steer, not newline (default Newline binding is alt+enter)"
    );
    assert!(app.input.is_empty());
    // idle alt+enter stays a newline (the rebindable Action::Newline default)
    app.busy = false;
    app.input = "a".chars().collect();
    app.cursor = 1; // typing position, not the default 0
    app.key(
        crossterm::event::KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::ALT,
            crossterm::event::KeyEventKind::Press,
        ),
        &mut serve,
    );
    let typed: String = app.input.iter().collect();
    assert_eq!(typed, "a\n", "idle alt+enter inserts a newline");
}

#[test]
fn editlast_arms_confirms_and_preloads_the_original_prompt() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // first press: confirmation notice, nothing sent (code rollback is destructive)
    app.key(
        crossterm::event::KeyEvent::new_with_kind(
            KeyCode::Char('e'),
            KeyModifiers::ALT,
            crossterm::event::KeyEventKind::Press,
        ),
        &mut serve,
    );
    assert!(serve.sent.is_empty(), "first press only arms");
    assert!(app.editlast_armed);
    assert!(app.lines.iter().any(|l| l.text.contains("再按一次")));
    // a different key disarms
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut serve,
    );
    assert!(!app.editlast_armed, "esc cancels the arming");
    // second press after re-arming sends the command
    app.key(
        crossterm::event::KeyEvent::new_with_kind(
            KeyCode::Char('e'),
            KeyModifiers::ALT,
            crossterm::event::KeyEventKind::Press,
        ),
        &mut serve,
    );
    app.key(
        crossterm::event::KeyEvent::new_with_kind(
            KeyCode::Char('e'),
            KeyModifiers::ALT,
            crossterm::event::KeyEventKind::Press,
        ),
        &mut serve,
    );
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "editlast");
    let rid = sent["id"].as_u64().unwrap();
    // the rewound prompt comes back verbatim into the input box
    app.frame(
        json!({"type": "result", "id": rid, "ok": true,
                   "data": {"prompt": "原来的句子，含\n换行", "turnDropped": 1}}),
        &mut serve,
    );
    let typed: String = app.input.iter().collect();
    assert_eq!(typed, "原来的句子，含\n换行");
    assert!(!app.editlast_armed);
}

#[test]
fn permission_c_copies_without_answering() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.permission = Some(Permission {
        request: 1,
        name: "bash".into(),
        detail: "rm -rf build/".into(),
        reason: "deletes files".into(),
        brief: "删除（递归+强制）：build/".into(),
        rules: Vec::new(),
    });
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
        &mut serve,
    );
    assert!(app.permission.is_some(), "modal stays open after copy");
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("命令已复制"))
    );
    assert!(serve.sent.is_empty(), "no answer was sent");
}

#[test]
fn find_existing_file_path_click_targets() {
    let dir = std::env::temp_dir().join("tango-click");
    std::fs::create_dir_all(&dir).unwrap();
    let real = dir.join("real-file.txt");
    std::fs::write(&real, "x").unwrap();
    // found when the click lands on the path itself, with trailing punctuation
    // and a :line suffix tolerated
    let line = format!("see {} failed", real.display());
    let on_path = 4 + real.display().to_string().chars().count() / 2;
    assert_eq!(
        find_existing_file_path(&line, on_path),
        Some(real.display().to_string())
    );
    // click anywhere else on the line → no match, even though the path exists
    assert_eq!(find_existing_file_path(&line, 1), None);
    assert_eq!(
        find_existing_file_path(&line, line.chars().count()),
        None,
        "click past the end of the line"
    );
    // ~ expansion
    let home = std::env::var("HOME").unwrap_or_default();
    let homefile = std::fs::canonicalize(&real).ok(); // skip if not under home
    if homefile.is_none() {
        let hf = std::path::Path::new(&home).join("tango-click-home-probe.txt");
        std::fs::write(&hf, "x").unwrap();
        let l2 = format!("open ~/{} now", hf.file_name().unwrap().to_string_lossy());
        let mid = 6 + hf.file_name().unwrap().to_string_lossy().chars().count() / 2;
        assert!(
            find_existing_file_path(&l2, mid).is_some(),
            "home expansion works"
        );
    }
    // not a file → no match, no panic
    assert_eq!(find_existing_file_path("no paths here at all", 3), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn markdown_table_wraps_each_column() {
    let long = "答错只多花一份计划，它猜的是人会说什么，只看最后几条截断消息";
    let texts = vec![
        "| quiet call | 跑在谁身上 | 判断依据 |".to_string(),
        "| --- | --- | --- |".to_string(),
        format!("| /flow 要不要写计划 | cheap end | {long} |"),
    ];
    let rows = render_markdown_table(&texts, 40);
    assert!(rows.len() > 3, "the long cell wraps onto more than one row");
    for (_, text) in &rows {
        assert!(
            display_width(text) <= 40,
            "row wider than the terminal: {text}"
        );
    }
    let header = rows.iter().find(|(_, t)| t.contains("判断依据")).unwrap();
    let why_col = display_width(&header.1[..header.1.find("判断依据").unwrap()]);
    let who_col = display_width(&header.1[..header.1.find("跑在谁身上").unwrap()]);
    let first = rows.iter().find(|(_, t)| t.contains("cheap end")).unwrap();
    assert_eq!(
        display_width(&first.1[..first.1.find("cheap end").unwrap()]),
        who_col,
        "the second column starts at the same place on every row"
    );
    assert_eq!(
        display_width(&first.1[..first.1.find('答').unwrap()]),
        why_col,
        "the third column starts at the same place on the first body row"
    );
    let cont = rows
        .iter()
        .find(|(_, t)| t.contains("截断消息") && !t.contains("cheap"))
        .expect("the third column continues on its own row");
    let tail = cont.1.find(|c: char| c != ' ').unwrap();
    assert_eq!(
        display_width(&cont.1[..tail]),
        why_col,
        "the continuation stays in the third column: {}",
        cont.1
    );
}

#[test]
fn markdown_table_in_the_chat_keeps_its_columns() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let mut app = App::new();
    app.stream = "\
| quiet call | 跑在谁身上 | 判断依据 |
| --- | --- | --- |
| /flow 要不要写计划 | cheap end | 答错只多花一份计划，它猜的是人会说什么，只看最后几条截断消息 |
"
    .into();
    app.commit_stream();
    let mut term = Terminal::new(TestBackend::new(40, 20)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let cont = app
        .chat_rows
        .iter()
        .find(|r| r.text.contains("截断消息") && !r.text.contains("cheap"))
        .expect("drawn table wraps the third column");
    assert!(
        cont.text.starts_with(' '),
        "a wrapped cell continues in its column, not at column 0: {}",
        cont.text
    );
    assert!(display_width(&cont.text) <= 40);
}

#[test]
fn take_links_rewrites_links_and_images() {
    with_lang(crate::lang::Lang::En, || {
        let (t, links) = take_links("see [docs](https://x.dev) and ![shot](/tmp/a.png) ok");
        assert_eq!(t, "see docs and [image: shot] ok");
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].label, "docs");
        assert_eq!(links[0].target, "https://x.dev");
        assert_eq!(links[1].label, "[image: shot]");
        assert_eq!(links[1].target, "/tmp/a.png");
        // empty alt falls back to a bare chip; empty link text shows the target
        let (t, links) = take_links("![](/tmp/b.png) [](https://y.dev)");
        assert_eq!(t, "[image] https://y.dev");
        assert_eq!(links[1].label, "https://y.dev");
        // not a link: no paren, or empty target — left verbatim
        let (t, links) = take_links("a [b] c [x]() [y]( )");
        assert_eq!(t, "a [b] c [x]() [y]( )");
        assert!(links.is_empty());
    });
}

#[test]
fn markdown_link_draws_underlined_in_the_accent() {
    use ratatui::{Terminal, backend::TestBackend};
    with_lang(crate::lang::Lang::En, || {
        let mut app = App::new();
        app.stream = "see [docs](https://x.dev) now".into();
        app.commit_stream();
        let mut t = Terminal::new(TestBackend::new(60, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let b = t.backend().buffer();
        let row_text = |y: u16| -> String { (0..60).map(|x| b[(x, y)].symbol()).collect() };
        let y = (0..20)
            .find(|&y| row_text(y).contains("see docs now"))
            .expect("the link label is drawn, syntax stripped");
        assert!(!row_text(y).contains("]("));
        let x = (0..60).find(|&x| b[(x, y)].symbol() == "d").unwrap();
        for dx in 0..4 {
            assert!(
                b[(x + dx, y)].modifier.contains(Modifier::UNDERLINED),
                "link label underlined at dx={dx}"
            );
        }
        assert!(!b[(x - 1, y)].modifier.contains(Modifier::UNDERLINED));
        assert!(!b[(x + 4, y)].modifier.contains(Modifier::UNDERLINED));
        // and it is a filled chip, not only coloured text: bg set, contrasting fg
        for dx in 0..4 {
            let c = &b[(x + dx, y)];
            assert_eq!(
                c.bg,
                ratatui::style::Color::Cyan,
                "chip background at dx={dx}"
            );
            assert_eq!(c.fg, ratatui::style::Color::Black, "chip text at dx={dx}");
        }
    });
}

#[test]
fn a_user_prompt_link_is_a_styled_chip_that_opens_on_double_click() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    with_lang(crate::lang::Lang::En, || {
        app.push_user("see [the docs](https://x.dev) now");
        let mut t = Terminal::new(TestBackend::new(70, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let b = t.backend().buffer();
        let row_text = |y: u16| -> String { (0..70).map(|x| b[(x, y)].symbol()).collect() };
        let y = (0..20)
            .find(|&y| row_text(y).contains("see the docs now"))
            .unwrap_or_else(|| {
                panic!(
                    "raw link syntax must be rendered: {:?}",
                    app.chat_rows.iter().map(|r| &r.text).collect::<Vec<_>>()
                )
            });
        assert!(!row_text(y).contains("]("), "markdown syntax stripped");
        // the label is `the docs`: the chip covers all of it and stops at `see `
        let label: Vec<char> = "the docs".chars().collect();
        let x = (0..70)
            .find(|&x| {
                (0..label.len()).all(|d| b[(x + d as u16, y)].symbol() == label[d].to_string())
            })
            .expect("the label is drawn");
        for dx in 0..label.len() as u16 {
            let c = &b[(x + dx, y)];
            assert!(
                c.modifier.contains(Modifier::UNDERLINED),
                "chip underlined at dx={dx}"
            );
            assert_eq!(
                c.bg,
                ratatui::style::Color::Cyan,
                "chip background at dx={dx}"
            );
        }
        assert_ne!(
            b[(x - 1, y)].bg,
            ratatui::style::Color::Cyan,
            "the chip stops at the label"
        );
        assert_eq!(
            b[(x + label.len() as u16, y)].bg,
            ratatui::style::Color::Reset,
            "and not the word after it"
        );
        // double-click the label opens the target, like a link in a reply
        let g = app
            .chat_rows
            .iter()
            .position(|r| r.text.contains("the docs"))
            .unwrap() as u16;
        let y = g - app.chat_scroll_offset as u16;
        dblclick(&mut app, y, x + 4);
        assert!(
            texts(&app)
                .iter()
                .any(|t| t.contains("Opening link https://x.dev")),
            "{:?}",
            texts(&app)
        );
        // the menu still sees the prompt exactly as typed, markdown included
        app.prompt_menu = app.lines.iter().position(|l| l.tone == Tone::User);
        assert_eq!(
            app.prompt_original().as_deref(),
            Some("see [the docs](https://x.dev) now")
        );
    });
}

#[test]
fn double_clicking_a_markdown_link_opens_it() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    with_lang(crate::lang::Lang::En, || {
        app.stream = "see [docs](https://x.dev) now".into();
        app.commit_stream();
        let mut t = Terminal::new(TestBackend::new(60, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let row = app
            .chat_rows
            .iter()
            .find(|r| r.text.contains("docs"))
            .unwrap();
        let y = app
            .chat_rows
            .iter()
            .position(|r| r.text.contains("docs"))
            .unwrap() as u16
            - app.chat_scroll_offset as u16;
        let x = row.text.find("docs").unwrap() as u16;
        dblclick(&mut app, y, x);
        assert!(
            texts(&app)
                .iter()
                .any(|t| t.contains("Opening link https://x.dev")),
            "{:?}",
            texts(&app)
        );
    });
}

#[test]
fn double_clicking_an_image_link_opens_the_image() {
    use ratatui::{Terminal, backend::TestBackend};
    let dir = std::env::temp_dir().join(format!("tango-link-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let img = dir.join("shot.png");
    std::fs::write(&img, b"x").unwrap();
    let mut app = App::new();
    with_lang(crate::lang::Lang::En, || {
        app.stream = format!("![shot]({})", img.display());
        app.commit_stream();
        let mut t = Terminal::new(TestBackend::new(60, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let y = app
            .chat_rows
            .iter()
            .position(|r| r.text.contains("[image: shot]"))
            .unwrap() as u16
            - app.chat_scroll_offset as u16;
        let x = app
            .chat_rows
            .iter()
            .find(|r| r.text.contains("[image: shot]"))
            .unwrap()
            .text
            .find("[image: shot]")
            .unwrap() as u16;
        dblclick(&mut app, y, x);
        assert!(
            texts(&app).iter().any(|t| t.contains("Opening image")),
            "{:?}",
            texts(&app)
        );
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore]
fn render_link_scene_to_html() {
    use ratatui::{Terminal, backend::TestBackend};
    with_lang(crate::lang::Lang::En, || {
        let mut app = App::new();
        app.stream = "Verified with the real labor duplicate pair:\n\n![jump destination](/tmp/rufang-shots/grouping-jump-return.png)\n\nsee [the docs](https://example.dev) and [return](https://example.dev/back) for details".into();
        app.commit_stream();
        app.push_user("check ![成本折扣](/tmp/token-gen-shots/groups-cost-discount.png) and [the docs](https://example.dev) please");
        let (w, h) = (72u16, 18u16);
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let b = t.backend().buffer();
        let color = |c: ratatui::style::Color| match c {
            ratatui::style::Color::Cyan => "#56b6c2".to_string(),
            ratatui::style::Color::Blue => "#61afef".to_string(),
            ratatui::style::Color::DarkGray => "#5c6370".to_string(),
            ratatui::style::Color::White => "#dcdfe4".to_string(),
            ratatui::style::Color::Black => "#282c34".to_string(),
            ratatui::style::Color::Green => "#98c379".to_string(),
            ratatui::style::Color::Yellow => "#e5c07b".to_string(),
            ratatui::style::Color::Red => "#e06c75".to_string(),
            ratatui::style::Color::Rgb(r, g, bb) => format!("#{r:02x}{g:02x}{bb:02x}"),
            _ => "#abb2bf".to_string(),
        };
        let mut html = String::from(
            "<html><head><meta charset='utf-8'><style>body{background:#282c34;margin:0;padding:16px}pre{font:14px/1.5 'SF Mono',Menlo,monospace;margin:0}</style></head><body><pre>",
        );
        for y in 0..h {
            for x in 0..w {
                let cell = &b[(x, y)];
                let sym = cell.symbol();
                let sym = if sym == " " { "&nbsp;" } else { sym };
                let mut css = format!("color:{}", color(cell.fg));
                if cell.bg != ratatui::style::Color::Reset {
                    css.push_str(&format!(";background:{}", color(cell.bg)));
                }
                if cell.modifier.contains(Modifier::UNDERLINED) {
                    css.push_str(";text-decoration:underline");
                }
                if cell.modifier.contains(Modifier::BOLD) {
                    css.push_str(";font-weight:bold");
                }
                if cell.modifier.contains(Modifier::ITALIC) {
                    css.push_str(";font-style:italic");
                }
                html.push_str(&format!("<span style='{css}'>{sym}</span>"));
            }
            html.push('\n');
        }
        html.push_str("</pre></body></html>");
        std::fs::write("/tmp/tango-shots/link-render.html", html).unwrap();
    });
}

#[test]
fn a_wrapped_link_label_stays_styled_and_clickable_on_every_row() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    with_lang(crate::lang::Lang::En, || {
        app.stream = "[a very long link label that wraps](https://x.dev)".into();
        app.commit_stream();
        let mut t = Terminal::new(TestBackend::new(20, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let rows: Vec<_> = app
            .chat_rows
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.text.contains("link") || r.text.contains("label") || r.text.contains("wraps")
            })
            .collect();
        assert!(
            rows.len() >= 2,
            "the label wraps: {:?}",
            app.chat_rows.iter().map(|r| &r.text).collect::<Vec<_>>()
        );
        let b = t.backend().buffer();
        for (g, r) in &rows {
            let y = *g as u16 - app.chat_scroll_offset as u16;
            let under = (0..20)
                .filter(|&x| b[(x, y)].modifier.contains(Modifier::UNDERLINED))
                .count();
            assert!(under > 0, "row {y} carries link styling: {}", r.text);
        }
        // clicking the second row's piece still resolves the whole label
        let (g, r) = rows.last().unwrap();
        let y = *g as u16 - app.chat_scroll_offset as u16;
        let x = r.text.chars().position(|c| c.is_alphabetic()).unwrap() as u16;
        dblclick(&mut app, y, x);
        assert!(
            texts(&app)
                .iter()
                .any(|t| t.contains("Opening link https://x.dev")),
            "{:?}",
            texts(&app)
        );
    });
}

#[test]
fn wrap_chat_rows_tracks_char_ranges() {
    let texts = vec![
        "short".to_string(),
        "alpha beta gamma delta".to_string(), // wraps at width 11
        "一很长的中文字符串没有任何空格所以只能硬切".to_string(), // CJK hard-split
    ];
    let rows = wrap_chat_rows(&texts, 11);
    // row 0 = whole short line
    assert_eq!(rows[0].text, "short");
    assert_eq!(rows[0].ce, 5);
    // line 1 word-wraps; every row's concatenation restores the full text
    let l1: String = rows
        .iter()
        .filter(|r| r.line == 1)
        .map(|r| r.text.as_str())
        .collect();
    assert_eq!(l1, "alpha beta gamma delta");
    // CJK hard-split also restores exactly
    let l2: String = rows
        .iter()
        .filter(|r| r.line == 2)
        .map(|r| r.text.as_str())
        .collect();
    assert_eq!(l2, texts[2]);
    // char ranges are contiguous and in-bounds
    let mut prev = 0usize;
    for r in rows.iter().filter(|r| r.line == 1) {
        assert_eq!(r.cs, prev);
        prev = r.ce;
    }
}

#[test]
fn char_selection_copies_exact_dragged_text() {
    let mut app = App::new();
    app.chat_inner_w = 40;
    app.chat_scroll_offset = 0;
    app.chat_rows = wrap_chat_rows(
        &[
            "the quick brown fox jumps".to_string(),
            "second line here".to_string(),
        ],
        40,
    );
    // drag from row 0 col 4 to row 0 col 9 → exactly "quick"
    app.sel_anchor_pos = Some((0, 4));
    app.sel_end_pos = Some((0, 9));
    assert_eq!(app.selected_text(0).unwrap(), "quick");
    // across rows: row 0 col 20 → row 1 col 6 → "jumps" + "\n" + "second"
    app.sel_anchor_pos = Some((0, 20));
    app.sel_end_pos = Some((1, 6));
    assert_eq!(app.selected_text(0).unwrap(), "jumps\nsecond");
    // reverse drag normalizes
    app.sel_anchor_pos = Some((1, 6));
    app.sel_end_pos = Some((0, 20));
    assert_eq!(app.selected_text(0).unwrap(), "jumps\nsecond");
    // release clears and reports char count
    app.sel_anchor_pos = Some((0, 4));
    app.sel_end_pos = Some((0, 9));
    app.chat_release(0, 0, 9);
    assert!(app.sel_anchor_pos.is_none());
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("已复制 5 个字符"))
    );
}

#[test]
fn chat_viewer_opens_only_on_release_over_path() {
    let mut app = App::new();
    let dir = std::env::temp_dir().join("tango-press");
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("target.md");
    std::fs::write(&f, "CONTENT").unwrap();
    // mirror the real geometry: banner row 0, prompt row 1, width 200
    app.chat_inner_w = 200;
    app.chat_scroll_offset = 0;
    app.chat_rows = wrap_chat_rows(
        &[
            "tango serve banner".to_string(),
            format!("❯ 看下 {}", f.display()),
            "看到了文件内容".to_string(),
        ],
        200,
    );
    // press alone never opens the viewer — it starts a selection
    app.chat_press(1, 30);
    assert!(
        app.viewer.is_none(),
        "mouse down must not open the file viewer"
    );
    assert_eq!(app.sel_anchor_pos, Some((1, 30)));
    // a single click (release, no second press) still opens nothing
    app.chat_release(0, 1, 30);
    assert!(
        app.viewer.is_none(),
        "single click must not open the viewer"
    );
    // double-click on the path → viewer opens, selection cleared
    dblclick(&mut app, 1, 30);
    let v = app.viewer.as_ref().expect("viewer opened on double-click");
    assert!(v.read_only);
    assert!(v.title.contains("target.md"));
    assert_eq!(v.text, "CONTENT");
    assert!(app.sel_anchor_pos.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn chat_release_off_path_opens_no_viewer() {
    let mut app = App::new();
    let dir = std::env::temp_dir().join("tango-offpath");
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("cfg.json");
    std::fs::write(&f, "{}").unwrap();
    app.chat_inner_w = 200;
    app.chat_scroll_offset = 0;
    app.chat_rows = wrap_chat_rows(&[format!("已改好：不动 {}", f.display())], 200);
    // click (press+release) on the leading text, not the path
    app.chat_press(0, 3);
    app.chat_release(0, 0, 3);
    assert!(
        app.viewer.is_none(),
        "release off the path must not open the viewer"
    );
    // even a double-click off the path opens nothing
    dblclick(&mut app, 0, 3);
    assert!(
        app.viewer.is_none(),
        "double-click off the path opens nothing"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_option_with_nothing_to_choose_or_one_that_repeats_is_left_out() {
    let mut app = App::new();
    // the model left bare numbers and a repeat among the options
    app.stream = "怎么开始？\n?choice\n1. 开始读码\n   只读不改\n2. 先改 origin\n3. 先不动\n4. 1\n   这行是 4 的注释\n5. 2\n6. **开始读码**\n   重复项的注释\n7. ——\n\n正文".into();
    app.commit_stream();
    let c = app.choices.as_ref().expect("the panel opened");
    let labels: Vec<&str> = c.options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(labels, vec!["开始读码", "先改 origin", "先不动"]);
    assert_eq!(
        c.options[0].note.as_deref(),
        Some("只读不改"),
        "a kept option keeps its annotation"
    );
    assert_eq!(
        c.options[2].note, None,
        "a left-out option's annotation does not land on the one before it"
    );
    assert!(
        app.todos
            .iter()
            .all(|t| !matches!(&t.kind, TodoKind::Choice { options, .. } if options.len() != 3))
    );
}

#[test]
fn a_choice_of_bare_numbers_alone_shows_no_panel() {
    let mut app = App::new();
    app.stream = "选哪个？\n?choice\n1. 2\n2. 3\n\n正文".into();
    app.commit_stream();
    assert!(app.choices.is_none());
    assert!(app.todos.is_empty());
}

#[test]
fn an_option_key_ignores_case_space_and_emphasis() {
    assert!(markers::option_says_something("现在就改"));
    assert!(markers::option_says_something("30 分钟"));
    assert!(!markers::option_says_something("1"));
    assert!(!markers::option_says_something("-->"));
    assert_eq!(
        markers::option_key("**Now** do it"),
        markers::option_key("now doit")
    );
    assert_ne!(
        markers::option_key("改 origin"),
        markers::option_key("改 upstream")
    );
}

#[test]
fn a_closed_choices_panel_leaves_no_click_targets_over_the_chat() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    let mut t = Terminal::new(TestBackend::new(120, 30)).unwrap();
    app.stream = "?choice\n1. 提交\n2. 再看看".into();
    app.commit_stream();
    t.draw(|f| app.draw(f)).unwrap();
    let (row, _) = *app.choice_rows.first().expect("the panel drew its rows");
    // the panel goes away; the chat grows back over where its rows were
    app.choices = None;
    t.draw(|f| app.draw(f)).unwrap();
    assert!(
        app.choice_rows.is_empty(),
        "stale rows: {:?}",
        app.choice_rows
    );
    // a "Send to input" label sitting on that old row takes the click
    app.sel_send = Some((
        "boom".into(),
        Rect {
            x: row.x + 10,
            y: row.y,
            width: 17,
            height: 1,
        },
    ));
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        row.x + 12,
        row.y,
    );
    assert!(app.sel_send.is_none());
    assert_eq!(app.input.iter().collect::<String>(), "`boom` ");
}

#[test]
fn a_chat_selection_quotes_into_the_input_box() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // a terminal draw sizes chat_area, which the release clamps the label into;
    // it also rebuilds chat_rows, so the rows are laid in after it
    use ratatui::{Terminal, backend::TestBackend};
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    app.chat_inner_w = 200;
    app.chat_scroll_offset = 0;
    app.chat_rows = wrap_chat_rows(&["看这条错误 Error: boom at line 3".to_string()], 200);
    app.chat_press(0, 4);
    app.chat_drag(0, 30);
    app.chat_release(0, 0, 30);
    let (text, rect) = app.sel_send.clone().expect("the affordance armed");
    assert!(text.contains("Error: boom"), "{text}");
    assert!(
        rect.y == app.chat_area.y + 1 && rect.width >= 6,
        "right under the release: {rect:?}"
    );
    // clicking it quotes into the input box
    mouse(
        &mut app,
        &mut serve,
        MouseEventKind::Down(MouseButton::Left),
        rect.x,
        rect.y,
    );
    assert!(app.sel_send.is_none(), "used up");
    let input: String = app.input.iter().collect();
    assert!(
        input.starts_with("`条错误 Error: boom at line`"),
        "single clean line gets inline backticks: {input}"
    );
    assert_eq!(app.cursor, app.input.len(), "cursor sits after the quote");
    // any key dismisses a fresh one
    app.input.clear();
    app.cursor = 0;
    app.chat_press(0, 4);
    app.chat_drag(0, 30);
    app.chat_release(0, 0, 30);
    assert!(app.sel_send.is_some());
    app.key(KeyCode::Char('x').into(), &mut serve);
    assert!(app.sel_send.is_none(), "any key dismisses");
    let input: String = app.input.iter().collect();
    assert_eq!(input, "x", "the keypress itself, nothing inserted");
}

#[test]
fn quote_for_input_marks_multi_line_and_backticked_text_as_a_block() {
    assert_eq!(App::quote_for_input("boom"), "`boom` ");
    assert_eq!(App::quote_for_input("  a b  "), "`a b` ");
    // multi-line: a Markdown quote block, one `> ` per line
    assert_eq!(
        App::quote_for_input("line 1\nline 2"),
        "> line 1\n> line 2\n"
    );
    // contains a backtick: the inline form would break
    assert_eq!(App::quote_for_input("use `x`"), "> use `x`\n");
    // existing input is kept, the quote follows on its own line
    let mut app = App::new();
    app.input = "这是什么".chars().collect();
    app.cursor = app.input.len();
    app.send_selection_to_input("line 1\nline 2");
    let input: String = app.input.iter().collect();
    assert_eq!(input, "这是什么\n> line 1\n> line 2\n");
}

#[test]
fn chat_drag_from_path_line_copies_instead_of_viewing() {
    let mut app = App::new();
    let dir = std::env::temp_dir().join("tango-drag");
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("notes.txt");
    std::fs::write(&f, "N").unwrap();
    app.chat_inner_w = 200;
    app.chat_scroll_offset = 0;
    app.chat_rows = wrap_chat_rows(&[format!("看 {}", f.display())], 200);
    // start the drag on the path itself, move, release elsewhere → copy, no viewer
    app.chat_press(0, 4);
    app.chat_drag(0, 20);
    app.chat_release(0, 0, 20);
    assert!(app.viewer.is_none(), "a drag is a selection, not a click");
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("已复制")),
        "dragged text was copied"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn program_status_reports_prompt_work_and_waits() {
    use crate::status::ProgramStatus;
    let mut app = App::new();
    assert_eq!(app.program_status(), ProgramStatus::Idle);
    app.busy = true;
    assert_eq!(app.program_status(), ProgramStatus::Working);
    app.permission = Some(Permission {
        request: 1,
        name: "bash".into(),
        detail: String::new(),
        reason: String::new(),
        brief: String::new(),
        rules: Vec::new(),
    });
    assert_eq!(
        app.program_status(),
        ProgramStatus::BlockedPermission,
        "a mid-turn permission dialog outranks busy"
    );
    app.permission = None;
    app.busy = false;
    app.stream = "?choice\n1. a\n2. b".into();
    app.commit_stream();
    assert_eq!(app.program_status(), ProgramStatus::BlockedQuestion);
    app.choices_collapsed = true;
    assert_eq!(
        app.program_status(),
        ProgramStatus::Idle,
        "a collapsed panel leaves a plain input box"
    );
}

#[test]
fn choice_block_parses_into_panel_and_todo() {
    let mut app = App::new();
    app.stream = "修复方法如上。\n?choice\n1. 现在就改\n2. 先看测试再改\n3. 不改".into();
    app.commit_stream();
    let c = app.choices.as_ref().expect("choice panel armed");
    let labels: Vec<&str> = c.options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(labels, vec!["现在就改", "先看测试再改", "不改"]);
    assert!(!app.choices_collapsed, "panel visible on arrival");
    assert_eq!(app.todos.len(), 1, "unanswered choice also lands in todo");
    // the marker block never shows as raw chat text
    assert!(app.lines.iter().any(|l| l.text.contains("修复方法如上")));
    assert!(
        !app.lines.iter().any(|l| l.text.contains("?choice")),
        "marker stripped from chat"
    );
    assert!(
        !app.lines.iter().any(|l| l.text.contains("1. 现在就改")),
        "options live in the panel, not the transcript"
    );
}

#[test]
fn choice_annotations_and_preview_parse() {
    let mut app = App::new();
    app.stream = "要去执行吗？?choice\n| cd ~/x && tools/run.sh\n| TV_HOST=h tools/run.sh 2>&1 | tail -20\n1. 执行\n   跑完直接提交\n2. 只跑不提交\n3. 不执行".into();
    app.commit_stream();
    let c = app.choices.as_ref().expect("choice panel armed");
    assert_eq!(
        c.preview,
        vec![
            "cd ~/x && tools/run.sh",
            "TV_HOST=h tools/run.sh 2>&1 | tail -20"
        ],
        "| lines become the bar-indented preview block"
    );
    assert_eq!(c.options[0].label, "执行");
    assert_eq!(
        c.options[0].note.as_deref(),
        Some("跑完直接提交"),
        "indented line annotates the option above"
    );
    assert_eq!(c.options[1].note, None, "annotations are per-option");
    // preview and annotations never leak into the transcript as raw text
    assert!(!app.lines.iter().any(|l| l.text.contains("| cd ~/x")));
    assert!(!app.lines.iter().any(|l| l.text.contains("跑完直接提交")));
}

#[test]
fn tab_completes_slash_commands_while_a_turn_runs() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.busy = true;
    for ch in "/mo".chars() {
        app.key(KeyCode::Char(ch).into(), &mut serve);
    }
    assert!(app.popup.is_some(), "the palette opens mid-turn too");
    app.key(KeyCode::Tab.into(), &mut serve);
    let typed: String = app.input.iter().collect();
    assert_eq!(
        typed, "/model ",
        "tab completes to the first match while busy"
    );
}

#[test]
fn tab_cycles_argument_candidates_zsh_style() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    type_str(&mut app, &mut serve, "/mode ");
    assert_eq!(
        app.popup.as_ref().unwrap().items.len(),
        5,
        "all modes offered after the space"
    );
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(
        typed(&app),
        "/mode plan",
        "first tab inserts the first candidate"
    );
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(
        typed(&app),
        "/mode confirm",
        "next tab swaps in the next one"
    );
    app.key(KeyCode::BackTab.into(), &mut serve);
    assert_eq!(typed(&app), "/mode plan", "shift+tab goes back");
    app.key(KeyCode::BackTab.into(), &mut serve);
    assert_eq!(typed(&app), "/mode readonly", "and wraps around");
    app.key(KeyCode::Esc.into(), &mut serve);
    assert!(app.popup.is_none());

    // one match: inserted and the menu closes
    app.clear_input();
    type_str(&mut app, &mut serve, "/mode a");
    let items = app.popup.as_ref().unwrap().items.clone();
    assert_eq!(items, vec!["ask", "auto"], "prefix filter");
    app.clear_input();
    type_str(&mut app, &mut serve, "/mode re");
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(typed(&app), "/mode readonly");
    assert!(
        app.popup.is_none(),
        "a single candidate completes and closes"
    );

    app.clear_input();
    type_str(&mut app, &mut serve, "/effort h");
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(typed(&app), "/effort high");
}

#[test]
fn model_send_and_resume_complete_from_quiet_fetches() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.arg_models = vec![
        "zhipu-plan/glm-5.3".into(),
        "zhipu-plan/glm-5.4".into(),
        "apikeyfan/claude-opus-5-5".into(),
    ];
    app.arg_sessions = vec![
        (
            "c81e407d-1111-4222-8333-aaaaaaaaaaaa".into(),
            "1 小时前 · 信箱".into(),
            true,
        ),
        (
            "d7d868f3-1111-4222-8333-bbbbbbbbbbbb".into(),
            "2 小时前 · 投稿".into(),
            false,
        ),
    ];
    type_str(&mut app, &mut serve, "/model glm54");
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(
        typed(&app),
        "/model zhipu-plan/glm-5.4",
        "subsequence match like the picker"
    );

    app.clear_input();
    type_str(&mut app, &mut serve, "/model zhi glm 5.4");
    assert_eq!(
        app.popup.as_ref().unwrap().items,
        vec!["zhipu-plan/glm-5.4"],
        "each word filters the model list"
    );

    app.clear_input();
    type_str(&mut app, &mut serve, "/send ");
    assert_eq!(
        app.popup.as_ref().unwrap().items,
        vec!["bbbbbbbbbbbb"],
        "the current session is never a target"
    );
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(
        typed(&app),
        "/send bbbbbbbbbbbb ",
        "a space follows: the message comes next"
    );
    assert!(app.popup.is_none());

    app.clear_input();
    type_str(&mut app, &mut serve, "/resume bb");
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(typed(&app), "/resume bbbbbbbbbbbb");

    // the frames that fill the caches
    app.pending.push((7, Pending::ArgSessions));
    app.frame(
        serde_json::json!({"type":"result","id":7,"ok":true,"data":{"sessions":[
                {"id":"e1","name":"","topic":"t","ago":"刚刚","current":false}]}}),
        &mut serve,
    );
    assert_eq!(
        app.arg_sessions,
        vec![("e1".to_string(), "刚刚 · t".to_string(), false)]
    );
    assert!(
        app.lines.iter().all(|l| !l.text.contains("e1")),
        "quiet: nothing printed"
    );
}

#[test]
fn inter_session_commands_offer_and_prefill_the_session_alias() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    // argument completion for /send and /resume inserts the alias when known
    app.pending.push((7, Pending::ArgSessions));
    app.frame(
        json!({"type":"result","id":7,"ok":true,"data":{"sessions":[
                {"id":"e2222222-1111-4222-8333-cccccccccccc","name":"","topic":"写稿",
                 "ago":"刚刚","alias":"投稿","current":false}]}}),
        &mut serve,
    );
    assert_eq!(
        app.session_aliases
            .get("e2222222-1111-4222-8333-cccccccccccc")
            .map(String::as_str),
        Some("投稿")
    );
    type_str(&mut app, &mut serve, "/send ");
    assert_eq!(app.popup.as_ref().unwrap().items, vec!["投稿"]);
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(typed(&app), "/send 投稿 ", "the alias follows /send");
    app.clear_input();
    type_str(&mut app, &mut serve, "/resume 投");
    app.key(KeyCode::Tab.into(), &mut serve);
    assert_eq!(typed(&app), "/resume 投稿");

    // the /share picker prefills the alias too, and the picker row names it
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/share", &mut serve);
    let id = serde_json::from_str::<Value>(&serve.sent[0]).unwrap()["id"]
        .as_u64()
        .unwrap();
    app.frame(
            json!({"type":"result","id":id,"ok":true,"data":{"sessions":[
                {"id":"ffff0000","topic":"另一个会话","alias":"审稿","at":"2026-11-23T10:00:00Z","current":false}]}}),
            &mut serve,
        );
    let p = app.picker.as_ref().expect("picker");
    assert!(
        p.items[0].label.contains("审稿"),
        "row shows the alias: {}",
        p.items[0].label
    );
    app.accept_picker(&mut serve);
    assert_eq!(app.input.iter().collect::<String>(), "/share 审稿 ");

    // the /send target picker's message box leads with the alias
    app.picker = Some(Picker::new(
        PickerKind::SendTarget,
        vec![PickItem {
            id: "ffff0000".into(),
            label: "审稿".into(),
            note: String::new(),
            warn: false,
            current: false,
            group: String::new(),
        }],
    ));
    app.accept_picker(&mut serve);
    assert_eq!(app.input.iter().collect::<String>(), "/send 审稿 ");
}
