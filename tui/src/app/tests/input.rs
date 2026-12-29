use super::*;

#[test]
fn latest_full_text_opens_in_viewer_without_moving_chat() {
    let mut app = App::new();
    app.push_user(&"x".repeat(1000));
    app.nvim = Some(None); // internal-viewer behavior does not depend on the host's editors
    app.scroll_back = 7;
    app.open_latest_viewer();
    assert_eq!(app.scroll_back, 7);
    assert_eq!(app.viewer.as_ref().unwrap().text, "x".repeat(1000));
    assert_eq!(app.viewer.as_ref().unwrap().title, "粘贴上下文");
}

#[test]
fn detected_nvim_prompts_before_the_first_external_view() {
    let mut app = App::new();
    app.push_user(&"x".repeat(1000));
    app.nvim = Some(Some(Neovim {
        executable: "nvim".into(),
    }));
    // a chat line's output (ctrl+o / double-click) is a quick look: the built-in
    // dialog even with nvim around and nvimViewer=readonly — no picker, no nvim
    app.nvim_preference = "readonly".into();
    app.open_latest_viewer();
    assert!(app.picker.is_none() && app.pending_viewer.is_none());
    assert_eq!(app.viewer.as_ref().unwrap().text, "x".repeat(1000));
    app.viewer = None;
    // other views (session preview …) still ask once
    app.nvim_preference = "ask".into();
    app.request_viewer(Viewer::read_only("会话预览", "p"));
    assert_eq!(
        app.picker.as_ref().map(|p| p.kind),
        Some(PickerKind::NvimBackend)
    );
    assert!(app.pending_viewer.is_some());
    assert!(app.viewer.is_none());
}

#[test]
fn edited_content_requires_an_explicit_resolution() {
    let mut app = App::new();
    let viewer = Viewer::with_source("粘贴上下文", "old", 0, Some(PromptState::Completed));
    app.finish_nvim(viewer, "new".into(), false);
    assert_eq!(
        app.picker.as_ref().map(|p| p.kind),
        Some(PickerKind::EditResolution)
    );
    assert!(app.edited.is_some());
    assert!(app.lines.iter().any(|l| l.text.contains("已经处理完成")));
}

#[test]
fn read_only_neovim_exit_returns_to_the_prompt() {
    let mut app = App::new();
    app.input = "draft".chars().collect();
    app.cursor = app.input.len();
    let viewer = Viewer::with_source("粘贴上下文", "old", 0, Some(PromptState::Completed));
    app.finish_nvim(viewer, "old".into(), true);
    assert!(app.viewer.is_none());
    assert!(app.picker.is_none());
    assert_eq!(app.input.iter().collect::<String>(), "draft");
    assert_eq!(app.cursor, 5);
}

#[test]
fn unchanged_neovim_edit_returns_to_the_prompt() {
    let mut app = App::new();
    let viewer = Viewer::with_source("粘贴上下文", "old", 0, Some(PromptState::Completed));
    app.finish_nvim(viewer, "old".into(), false);
    assert!(app.viewer.is_none());
    assert!(app.picker.is_none());
}

#[test]
fn multiline_paste_is_a_placeholder_followed_by_visible_typing() {
    let mut app = App::new();
    app.insert_paste("one\ntwo\nthree");
    app.insert_char('x');
    let rendered = app.rendered_input();
    assert_eq!(rendered.text, "[粘贴文本 #1 · 另 2 行]\nx");
    assert_eq!(rendered.cursor, rendered.text.chars().count());
    assert_eq!(app.input.iter().collect::<String>(), "one\ntwo\nthree\nx");
    assert!(app.input_height(80) >= 3);
}

#[test]
fn click_row_maps_to_the_visible_expandable_card() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    app.nvim_preference = "internal".into();
    app.push_tool("first", Tone::Muted, Some("one".into()));
    app.push_tool("second", Tone::Muted, Some("two".into()));
    app.push_tool("third", Tone::Muted, Some("three".into()));
    {
        let mut terminal = Terminal::new(TestBackend::new(80, 19)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }
    // short lines: one display row each, top-anchored at chat y=0
    app.chat_press(1, 3);
    app.chat_release(0, 1, 3);
    assert!(app.viewer.is_none(), "a single click opens nothing");
    dblclick(&mut app, 1, 3);
    assert_eq!(app.viewer.as_ref().unwrap().text, "two");
    // a row past the last line (empty space) opens nothing new
    app.viewer = None;
    app.chat_last_click = None;
    let bottom = app.chat_area.height.saturating_sub(1) as u16;
    dblclick(&mut app, bottom, 3);
    assert!(app.viewer.is_none(), "clicking empty space opens nothing");
}

#[test]
fn click_on_plain_text_opens_no_viewer_despite_bubble_drift() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    app.nvim_preference = "internal".into();
    app.push_user("一句比较长的用户输入，占据多行气泡，为下面的行制造偏移");
    app.push("当前模型未标注视觉能力，图片仍会随消息发送", Tone::Muted);
    app.push_tool(
        "⚙ bash",
        Tone::Muted,
        Some("popup.png: PNG image data".into()),
    );
    {
        let mut terminal = Terminal::new(TestBackend::new(80, 19)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    }
    // the notice line: a plain line with no output. The old code walked a naive
    // wrap that ignored the bubble's border rows, resolved several rows too far
    // down, and opened the bash card's viewer instead.
    let notice_row = app
        .chat_rows
        .iter()
        .position(|r| {
            app.chat_lines()
                .get(r.line)
                .is_some_and(|l| l.text.starts_with("当前模型") && l.output.is_none())
        })
        .unwrap() as u16;
    app.chat_press(notice_row, 5);
    app.chat_release(0, notice_row, 5);
    assert!(app.viewer.is_none(), "plain notice must not open a viewer");
    dblclick(&mut app, notice_row, 5);
    assert!(
        app.viewer.is_none(),
        "double-clicking a notice still opens nothing"
    );
    // the tool line still opens exactly its own output
    let tool_row = app
        .chat_rows
        .iter()
        .position(|r| {
            app.chat_lines()
                .get(r.line)
                .is_some_and(|l| l.text.starts_with("⚙ bash"))
        })
        .unwrap() as u16;
    app.chat_last_click = None;
    dblclick(&mut app, tool_row, 5);
    assert_eq!(
        app.viewer.as_ref().unwrap().text,
        "popup.png: PNG image data"
    );
}

#[test]
fn hello_configures_custom_keys_and_vim() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({
            "type": "hello", "sessionId": "12345678", "model": "mock/mock",
            "mode": "ask", "editor": "vim", "keys": { "expandTools": "ctrl+u" }, "tools": []
        }),
        &mut serve,
    );
    assert!(app.keys.matches(
        Action::ExpandTools,
        crossterm::event::KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)
    ));
    assert!(app.vim);
    assert_eq!(app.edit_mode, EditMode::Insert);
    assert!(
        app.lines
            .iter()
            .any(|line| line.text.contains("Vim 已开启"))
    );
}

#[test]
fn vim_status_bar_names_the_active_mode() {
    use ratatui::{Terminal, backend::TestBackend};

    let mut app = App::new();
    app.vim = true;
    for (edit_mode, command, expected) in [
        (EditMode::Insert, None, "VIM INSERT"),
        (EditMode::Normal, None, "VIM NORMAL"),
        (EditMode::Normal, Some("wq"), "VIM COMMAND"),
    ] {
        app.edit_mode = edit_mode;
        app.vim_command = command.map(str::to_string);
        let mut terminal = Terminal::new(TestBackend::new(60, 10)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let buffer = terminal.backend().buffer();
        let row = |y| (0..60).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        assert!(
            row(9).contains(expected),
            "missing {expected:?} in bottom row"
        );
        assert!(!row(0).contains("VIM"));
    }
}

#[test]
fn vim_normal_mode_moves_deletes_and_returns_to_insert() {
    let mut app = App::new();
    app.vim = true;
    app.edit_mode = EditMode::Normal;
    app.input = "abc".chars().collect();
    app.cursor = 3;
    assert!(app.normal_edit(KeyCode::Char('h')));
    assert_eq!(app.cursor, 2);
    assert!(app.normal_edit(KeyCode::Char('x')));
    assert_eq!(app.input.iter().collect::<String>(), "ab");
    assert!(app.normal_edit(KeyCode::Char('0')));
    assert_eq!(app.cursor, 0);
    assert!(app.normal_edit(KeyCode::Char('$')));
    assert_eq!(app.cursor, 2);
    assert!(app.normal_edit(KeyCode::Char('i')));
    assert_eq!(app.edit_mode, EditMode::Insert);
}

#[test]
fn vim_j_k_move_the_input_cursor_without_scrolling_chat() {
    let mut app = App::new();
    app.vim = true;
    app.edit_mode = EditMode::Normal;
    app.input = "first\nsecond\nthird".chars().collect();
    app.cursor = 9; // second line, display column 3
    app.scroll_back = 4;

    assert!(app.normal_edit(KeyCode::Char('k')));
    assert_eq!(app.cursor, 3);
    assert!(app.normal_edit(KeyCode::Char('j')));
    assert_eq!(app.cursor, 9);
    assert!(app.normal_edit(KeyCode::Char('j')));
    assert_eq!(app.cursor, 16);
    assert!(app.normal_edit(KeyCode::Char('j')));
    assert_eq!(app.cursor, 16); // already on the last line
    assert!(app.normal_edit(KeyCode::Char('k')));
    assert_eq!(app.cursor, 9);
    assert_eq!(app.scroll_back, 4);

    app.input = "longline\nx\nend".chars().collect();
    app.cursor = 6;
    assert!(app.normal_edit(KeyCode::Char('j')));
    assert_eq!(app.cursor, 10); // short target line clamps to its end
}

#[test]
fn hello_restores_session_cost() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({
            "type": "hello",
            "sessionId": "12345678-abcd",
            "model": "mock/mock",
            "mode": "ask",
            "totalCostUsd": 1.25,
            "tools": []
        }),
        &mut serve,
    );
    assert_eq!(app.cost, 1.25);
}

#[test]
fn multiline_input_cursor_matches_the_actual_wrapped_rows() {
    use ratatui::{
        Terminal,
        backend::{Backend, TestBackend},
    };

    let mut app = App::new();
    app.input = "one two three four five".chars().collect();
    app.cursor = app.input.len();
    let mut terminal = Terminal::new(TestBackend::new(14, 10)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();

    // rule + 3 text rows + the border; no pad/footer on a 10-row terminal
    assert_eq!(app.input_height(14), 5);
    assert_eq!(app.input_area.y, 4);
    assert_eq!(
        terminal.backend_mut().get_cursor_position().unwrap(),
        Position::new(INPUT_X + 3, 7)
    );
    let buffer = terminal.backend().buffer();
    let row = |y| (0..14).map(|x| buffer[(x, y)].symbol()).collect::<String>();
    // the text stops a column before the right border
    assert_eq!(row(5), "│ one two th │");
    assert_eq!(row(6), "│ ree four f │");
    assert_eq!(row(7), "│ ive        │");
    assert_eq!(row(8), "╰────────────╯");
}

#[test]
fn input_layout_handles_wide_chars_full_rows_and_left_movement() {
    let mut app = App::new();
    app.input = "ab中cd".chars().collect();
    app.cursor = app.input.len();
    let layout = app.input_layout(5);
    assert_eq!(layout.lines, vec!["ab中c", "d"]);
    assert_eq!((layout.cursor_row, layout.cursor_col), (1, 1));
    app.cursor = 2;
    let layout = app.input_layout(5);
    assert_eq!((layout.cursor_row, layout.cursor_col), (0, 2));

    app.input = "1234".chars().collect();
    app.cursor = 4;
    let layout = app.input_layout(4);
    assert_eq!(layout.lines, vec!["1234", ""]);
    assert_eq!((layout.cursor_row, layout.cursor_col), (1, 0));
}

#[test]
fn long_input_scrolls_the_hardware_cursor_into_view() {
    use ratatui::{
        Terminal,
        backend::{Backend, TestBackend},
    };

    let mut app = App::new();
    app.mode = "ask".into();
    app.model = "fan/opus".into();
    app.input = (1..=10)
        .map(|n| format!("line-{n}"))
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .collect();
    app.cursor = app.input.len();
    let mut terminal = Terminal::new(TestBackend::new(20, 14)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    assert_eq!(
        terminal.backend_mut().get_cursor_position().unwrap(),
        Position::new(INPUT_X + 7, 11)
    );
    let buffer = terminal.backend().buffer();
    let row = |y| (0..20).map(|x| buffer[(x, y)].symbol()).collect::<String>();
    assert!(row(4).starts_with("│ line-3"));
    assert!(row(11).starts_with("│ line-10"));
    // the bottom border is a real line under the text
    assert!(
        row(12).starts_with('╰') && row(12).ends_with('╯'),
        "{}",
        row(12)
    );
}

#[test]
fn collapsed_paste_and_later_typing_share_the_same_layout() {
    let mut app = App::new();
    app.insert_paste("one\ntwo\nthree");
    app.insert_char('x');
    let layout = app.input_layout(20);
    assert_eq!(layout.lines.len(), 3);
    assert_eq!(layout.lines[2], "x");
    assert_eq!((layout.cursor_row, layout.cursor_col), (2, 1));
}

#[test]
fn vim_insert_enter_adds_a_newline_without_submitting() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.vim = true;
    app.edit_mode = EditMode::Insert;
    app.input = "first".chars().collect();
    app.cursor = app.input.len();
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    assert!(serve.sent.is_empty());
    assert_eq!(app.input.iter().collect::<String>(), "first\n");
}

#[test]
fn alt_s_submits_the_complete_draft_in_both_vim_modes() {
    for edit_mode in [EditMode::Insert, EditMode::Normal] {
        let mut app = App::new();
        let mut serve = Serve::mock();
        app.vim = true;
        app.edit_mode = edit_mode;
        app.input = "one\ntwo".chars().collect();
        app.cursor = app.input.len();
        app.key(
            crossterm::event::KeyEvent::new(KeyCode::Char('s'), KeyModifiers::ALT),
            &mut serve,
        );
        assert_eq!(serve.sent.len(), 1);
        let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
        assert_eq!(sent["cmd"], "prompt");
        assert_eq!(sent["text"], "one\ntwo");
    }
}

/// Ctrl+S parks the draft (it does not send, even with a turn running); Alt+S sends,
/// and while a turn runs it queues, as Ctrl+S used to.
#[test]
fn ctrl_s_stashes_and_alt_s_sends_or_queues() {
    let ctrl_s = || crossterm::event::KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
    let alt_s = || crossterm::event::KeyEvent::new(KeyCode::Char('s'), KeyModifiers::ALT);
    // idle: Ctrl+S stashes, nothing goes out; Alt+S on the empty box does nothing
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.input = "half-written".chars().collect();
    app.key(ctrl_s(), &mut serve);
    assert!(app.input.is_empty());
    assert_eq!(app.stashed_drafts.len(), 1);
    assert!(serve.sent.is_empty(), "Ctrl+S no longer sends");
    app.key(alt_s(), &mut serve);
    assert!(serve.sent.is_empty(), "an empty box has nothing to send");
    // busy with a draft: Ctrl+S still only stashes; Alt+S queues the box
    app.busy = true;
    app.input = "next question".chars().collect();
    app.key(ctrl_s(), &mut serve);
    assert!(app.local_queue.is_empty(), "Ctrl+S no longer queues");
    assert!(app.input.is_empty(), "it stashes, busy or not");
    app.key(ctrl_s(), &mut serve); // the stash comes back
    assert_eq!(app.input.iter().collect::<String>(), "next question");
    app.key(alt_s(), &mut serve);
    assert_eq!(app.local_queue.len(), 1, "Alt+S queues while a turn runs");
    assert_eq!(app.local_queue[0].text, "next question");
    assert!(app.input.is_empty());
}

#[test]
fn vim_write_quit_commands_show_the_command_and_preserve_the_draft() {
    for command in ["wq", "wqa"] {
        let mut app = App::new();
        let mut serve = Serve::mock();
        app.vim = true;
        app.edit_mode = EditMode::Normal;
        app.input = "one\ntwo".chars().collect();
        app.cursor = app.input.len();
        let draft_height = app.input_height(80);
        for c in format!(":{command}").chars() {
            app.key(
                crossterm::event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                &mut serve,
            );
        }
        assert!(serve.sent.is_empty());
        let layout = app.input_layout(80);
        assert_eq!(layout.lines, vec!["one", "two", &format!(":{command}")]);
        assert_eq!(
            (layout.cursor_row, layout.cursor_col),
            (2, command.len() + 1)
        );
        assert_eq!(app.input_height(80), draft_height + 1);
        app.key(
            crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut serve,
        );
        assert_eq!(serve.sent.len(), 1);
        let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
        assert_eq!(sent["text"], "one\ntwo");
    }
}

#[test]
fn escaping_a_vim_command_does_not_clear_the_draft() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.vim = true;
    app.edit_mode = EditMode::Normal;
    app.input = "draft".chars().collect();
    app.cursor = app.input.len();
    for c in ":w".chars() {
        app.key(
            crossterm::event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            &mut serve,
        );
    }
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut serve,
    );
    assert_eq!(app.input.iter().collect::<String>(), "draft");
    assert_eq!(app.input_layout(80).lines, vec!["draft"]);
    assert!(serve.sent.is_empty());
}

#[test]
fn vim_slash_command_toggles_modal_editing() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/vim", &mut serve);
    assert!(app.vim);
    assert_eq!(app.edit_mode, EditMode::Insert);
    assert!(app.lines.last().unwrap().text.contains("Vim 已开启"));
    assert!(app.lines.last().unwrap().text.contains("Alt+S 发送"));
    app.edit_mode = EditMode::Normal;
    app.run_slash("/vim", &mut serve);
    assert!(!app.vim);
    assert_eq!(app.edit_mode, EditMode::Insert);
    assert!(app.lines.last().unwrap().text.contains("Vim 已关闭"));
    assert!(app.lines.last().unwrap().text.contains("Enter 发送"));
    assert!(!app.lines.last().unwrap().text.contains("Enter 换行"));
}

#[test]
fn ctrl_e_opens_the_current_draft_in_neovim_without_submitting() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.nvim = Some(Some(Neovim {
        executable: "nvim".into(),
    }));
    app.input = "one\ntwo".chars().collect();
    app.cursor = app.input.len();

    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
        &mut serve,
    );

    let request = app.nvim_request.as_ref().unwrap();
    assert_eq!(request.target, NvimTarget::Draft);
    assert_eq!(request.viewer.text, "one\ntwo");
    assert!(!request.read_only);
    assert!(serve.sent.is_empty());
}

#[test]
fn external_draft_edit_returns_to_input_without_a_resolution_or_submission() {
    let mut app = App::new();
    let serve = Serve::mock();
    app.input = "old".chars().collect();
    app.cursor = app.input.len();

    app.finish_draft_nvim("old", "new\ncomplete");

    assert_eq!(app.input.iter().collect::<String>(), "new\ncomplete");
    assert_eq!(app.cursor, app.input.len());
    assert!(app.viewer.is_none());
    assert!(app.picker.is_none());
    assert!(app.edited.is_none());
    assert!(serve.sent.is_empty());
}

#[test]
fn nvim_command_starts_an_empty_external_draft() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.nvim = Some(Some(Neovim {
        executable: "nvim".into(),
    }));

    app.run_slash("/nvim", &mut serve);

    let request = app.nvim_request.as_ref().unwrap();
    assert_eq!(request.target, NvimTarget::Draft);
    assert_eq!(request.viewer.text, "");
    assert!(serve.sent.is_empty());
}

#[test]
fn missing_neovim_preserves_the_current_draft() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.nvim = Some(None);
    app.input = "keep me".chars().collect();
    app.cursor = app.input.len();

    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
        &mut serve,
    );

    assert!(app.nvim_request.is_none());
    assert_eq!(app.input.iter().collect::<String>(), "keep me");
    assert!(app.lines.last().unwrap().text.contains("未检测到 Neovim"));
    assert!(serve.sent.is_empty());
}

#[test]
fn command_palette_filters_and_runs_the_selected_command() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
        &mut serve,
    );
    let picker = app.picker.as_ref().unwrap();
    assert_eq!(picker.kind, PickerKind::Command);
    assert!(picker.items.iter().any(|item| item.id == "/model"));
    assert!(picker.items.iter().any(|item| item.id == "/resume"));

    for c in "resu".chars() {
        app.key(
            crossterm::event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            &mut serve,
        );
    }
    let picker = app.picker.as_ref().unwrap();
    let visible = picker.filtered_items();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].id, "/resume");

    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );
    assert!(app.picker.is_none());
    assert_eq!(serve.sent.len(), 1);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "sessions");
}

#[test]
fn prompt_history_search_restores_without_submitting() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    for text in ["first", "second", "second"] {
        app.busy = false;
        app.input = text.chars().collect();
        app.cursor = app.input.len();
        app.send_prompt(&mut serve);
    }
    assert_eq!(app.prompt_history, vec!["first", "second"]);
    let sent_before = serve.sent.len();

    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
        &mut serve,
    );
    assert_eq!(
        app.picker.as_ref().map(|picker| picker.kind),
        Some(PickerKind::History)
    );
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE),
        &mut serve,
    );
    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut serve,
    );

    assert_eq!(app.input.iter().collect::<String>(), "first");
    assert_eq!(app.cursor, 5);
    assert!(app.picker.is_none());
    assert_eq!(serve.sent.len(), sent_before);
}

#[test]
fn draft_stash_restores_collapsed_pastes_and_cursor() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.insert_paste("one\ntwo\nthree");
    app.insert_char('x');
    let original = app.input.clone();
    let original_cursor = app.cursor;
    let original_rendered = app.rendered_input().text;

    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        &mut serve,
    );
    assert!(app.input.is_empty());
    assert!(app.pastes.is_empty());
    assert_eq!(app.stashed_drafts.len(), 1);

    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        &mut serve,
    );
    assert_eq!(app.input, original);
    assert_eq!(app.cursor, original_cursor);
    assert_eq!(app.rendered_input().text, original_rendered);
    assert!(app.stashed_drafts.is_empty());
    assert!(serve.sent.is_empty());
}

#[test]
fn draft_stash_is_a_lifo_stack() {
    let mut app = App::new();
    for text in ["first draft", "second draft", "third draft"] {
        app.input = text.chars().collect();
        app.cursor = app.input.len();
        app.toggle_draft_stash();
        assert!(app.input.is_empty(), "pushing clears the box");
    }

    for expected in ["third draft", "second draft", "first draft"] {
        app.toggle_draft_stash();
        assert_eq!(app.input.iter().collect::<String>(), expected);
        assert_eq!(app.cursor, app.input.len());
        // Sending or clearing the restored draft leaves the box empty for the next pop.
        app.clear_input();
    }
    app.toggle_draft_stash();
    assert!(app.input.is_empty(), "an exhausted stack stays empty");
}

#[test]
fn at_file_line_range_inlines_only_the_selected_lines() {
    let path = crate::nvim::write_temp("one\ntwo\nthree\nfour").unwrap();
    let path = path.to_string_lossy().to_string();
    for (suffix, expected) in [
        ("#2-3", "two\nthree"),
        ("#L2-L3", "two\nthree"),
        ("#4", "four"),
    ] {
        let token = format!("@{path}{suffix}");
        let (expanded, warns) = App::expand_at(&format!("look {token}"), None);
        assert_eq!(expanded, format!("look {path}{suffix}:\n{expected}"));
        assert!(warns.is_empty());
    }
    let _ = fs::remove_file(path);
}

#[test]
fn invalid_or_out_of_bounds_file_ranges_are_not_silently_expanded() {
    let path = crate::nvim::write_temp("one\ntwo").unwrap();
    let path = path.to_string_lossy().to_string();
    for suffix in ["#0", "#2-1", "#bad"] {
        let text = format!("keep @{path}{suffix}");
        let (expanded, warns) = App::expand_at(&text, None);
        assert_eq!(expanded, text);
        assert!(warns.is_empty());
    }
    let text = format!("keep @{path}#9");
    let (expanded, warns) = App::expand_at(&text, None);
    assert_eq!(expanded, text);
    assert_eq!(warns.len(), 1);
    let dir = format!("@{}#1-2", std::env::temp_dir().display());
    assert_eq!(App::expand_at(&dir, None).0, dir);
    let _ = fs::remove_file(path);
}

#[test]
fn unread_jump_bottom_preserves_the_reading_position() {
    use ratatui::{Terminal, backend::TestBackend};

    let mut app = App::new();
    let mut serve = Serve::mock();
    for n in 0..20 {
        app.push(format!("line-{n:02}"), Tone::Text);
    }
    let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    app.scroll_back = 5;
    terminal.draw(|f| app.draw(f)).unwrap();
    let row = |terminal: &Terminal<TestBackend>, y| {
        let buffer = terminal.backend().buffer();
        (0..40).map(|x| buffer[(x, y)].symbol()).collect::<String>()
    };
    // scrolling up shows the pill row, shrinking the chat by one row
    assert!(
        row(&terminal, 0).starts_with("line-08"),
        "unexpected first row: {:?}",
        row(&terminal, 0)
    );

    app.push("line-20", Tone::Text);
    app.push("line-21", Tone::Text);
    app.push("line-22", Tone::Text);
    terminal.draw(|f| app.draw(f)).unwrap();
    assert!(row(&terminal, 0).starts_with("line-08"));
    // fresh backend: TestBackend's cell diff mangles wide chars when a label grows in place
    let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let screen = (0..12)
        .map(|y| (0..40).map(|x| buffer[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        screen.replace(' ', "").contains("3行新内容"),
        "screen:\n{screen}"
    );
    // the pill has its own row above the input, centered, and covers no chat text
    assert_eq!(app.jump_area.y, app.input_area.y - 1);
    assert!(row(&terminal, app.jump_area.y - 1).starts_with("line-"));

    app.key(
        crossterm::event::KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL),
        &mut serve,
    );
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let screen = (0..12)
        .map(|y| (0..40).map(|x| buffer[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(screen.contains("line-22"));
    assert!(!screen.replace(' ', "").contains("行新内容"));
}

#[test]
fn ctrl_t_opens_a_searchable_transcript_without_moving_chat() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.push_user("first prompt");
    app.push("answer", Tone::Text);
    app.push_user("second prompt");
    app.scroll_back = 7;

    app.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
        &mut serve,
    );

    let viewer = app.viewer.as_ref().unwrap();
    assert!(viewer.transcript);
    assert!(viewer.text.contains("first prompt"));
    assert!(viewer.text.contains("second prompt"));
    assert_eq!(viewer.prompt_rows, vec![0, 2]);
    assert_eq!(app.scroll_back, 7);
    assert!(serve.sent.is_empty());
}

#[test]
fn focus_and_tool_errors_keep_failures_auditable() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({
            "type": "tool_result", "call": {"name": "bash", "input": {"command": "fail"}},
            "isError": true, "ms": 3, "output": "first failure\nsecond failure"
        }),
        &mut serve,
    );
    app.frame(
        json!({
            "type": "tool_result", "call": {"name": "bash", "input": {"command": "ok"}},
            "isError": false, "ms": 1, "output": "successful output"
        }),
        &mut serve,
    );
    // a failure is one warning-colored line with a hint; the output waits in the viewer
    let rendered = app.chat_lines();
    let fail = rendered
        .iter()
        .find(|l| l.text.contains("⚙ bash fail"))
        .unwrap();
    assert_eq!(fail.tone, Tone::Warning);
    assert!(fail.text.ends_with("· 出错 · 双击查看"), "{}", fail.text);
    assert!(!fail.text.contains('\n'));
    assert!(!rendered.iter().any(|l| l.text.contains("first failure")));
    assert_eq!(
        app.lines[0].output.as_deref(),
        Some("first failure\nsecond failure")
    );

    app.thinking = "private reasoning".into();
    app.commit_stream();
    app.run_slash("/focus", &mut serve);
    let focused = app.chat_lines();
    assert!(!focused.iter().any(|line| line.text.contains("⚙ bash ok")));
    assert!(
        !focused
            .iter()
            .any(|line| line.text.contains("private reasoning"))
    );
    assert!(focused.iter().any(|line| line.text.contains("⚙ bash fail")));

    app.run_slash("/focus", &mut serve);
    assert!(
        app.chat_lines()
            .iter()
            .any(|line| line.text.contains("⚙ bash ok"))
    );
}

#[test]
fn context_usage_appears_in_the_status_with_thresholds() {
    use ratatui::{Terminal, backend::TestBackend};

    let mut app = App::new();
    let mut serve = Serve::mock();
    app.frame(
        json!({
            "type": "hello", "sessionId": "12345678", "model": "mock/mock", "mode": "ask",
            "contextWindow": 200, "contextTokens": 40, "tools": []
        }),
        &mut serve,
    );
    assert_eq!(app.context_tone(), Tone::Success);
    app.frame(
        json!({
            "type": "turn_end", "usage": {"input": 160, "output": 2},
            "contextWindow": 200, "contextTokens": 160
        }),
        &mut serve,
    );
    assert_eq!(app.context_tone(), Tone::Error);
    let mut terminal = Terminal::new(TestBackend::new(100, 8)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let status = (0..100)
        .map(|x| buffer[(x, 7)].symbol())
        .collect::<String>();
    assert!(status.contains("ctx 160/200 80%"));
}

#[test]
fn full_access_dialog_renders_the_checkbox_and_button_on_one_row() {
    use ratatui::{Terminal, backend::TestBackend};
    for width in [39, 64, 100] {
        let mut app = App::new();
        app.full_access = Some(false);
        let mut term = Terminal::new(TestBackend::new(width, 30)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let y = app.full_access_buttons[0].0.y;
        let row: String = (0..width)
            .map(|x| {
                term.backend().buffer().content[y as usize * width as usize + x as usize].symbol()
            })
            .collect();
        // a wide glyph's second cell renders as a space: "启 用", "☑ "
        let compact: String = row.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            compact.contains("☐") && compact.contains("启用"),
            "{width}: {row:?}"
        );
        let toggle = app
            .full_access_buttons
            .iter()
            .find(|(_, a)| *a == FullAccessAction::Toggle)
            .unwrap()
            .0;
        let enable = app
            .full_access_buttons
            .iter()
            .find(|(_, a)| *a == FullAccessAction::Enable)
            .unwrap()
            .0;
        assert!(
            toggle.right() <= enable.x,
            "{width}: no overlap {:?} {:?}",
            toggle,
            enable
        );
        // the whole text fits on a normal terminal; a narrow one is cut, never wrapped over the button
        if width == 64 {
            assert!(compact.contains("并对自己的数据安全负责"), "{row:?}");
        }
    }
}

#[test]
fn auto_is_short_for_mode_auto_and_the_ack_dialog_is_clickable() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.mode = "ask".into();
    // /auto (and /yolo) open the same acknowledgement as /mode auto; nothing is sent yet
    for cmd in ["/auto", "/mode auto"] {
        app.run_slash(cmd, &mut serve);
        assert_eq!(app.full_access, Some(false), "{cmd}");
        app.key(KeyCode::Esc.into(), &mut serve);
    }
    assert!(
        serve.sent.is_empty(),
        "no set_mode before the acknowledgement"
    );
    // the checkbox row and the 启用 button are drawn as click targets
    app.run_slash("/auto", &mut serve);
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let target = |app: &App, a: FullAccessAction| {
        app.full_access_buttons
            .iter()
            .find(|(_, x)| *x == a)
            .map(|(r, _)| *r)
            .unwrap()
    };
    let click = |app: &mut App, serve: &mut Serve, r: Rect| {
        app.handle(
            Event::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: r.x + 2,
                row: r.y,
                modifiers: KeyModifiers::NONE,
            }),
            serve,
        );
    };
    let toggle = target(&app, FullAccessAction::Toggle);
    let enable = target(&app, FullAccessAction::Enable);
    assert!(
        toggle.y == enable.y && toggle.x < enable.x,
        "same row, 启用 on the right"
    );
    // 启用 while unchecked is refused, like Enter (the acknowledgement is not one click)
    click(&mut app, &mut serve, enable);
    assert_eq!(app.full_access, Some(false));
    assert!(serve.sent.is_empty());
    // clicking the checkbox row ticks it; clicking 启用 enables
    click(&mut app, &mut serve, toggle);
    assert_eq!(
        app.full_access,
        Some(true),
        "clicking the row ticks the box"
    );
    term.draw(|f| app.draw(f)).unwrap();
    let enable = target(&app, FullAccessAction::Enable);
    click(&mut app, &mut serve, enable);
    assert!(app.full_access.is_none());
    let sent: String = serve.sent.concat();
    assert!(
        sent.contains("\"set_mode\"") && sent.contains("\"auto\""),
        "{sent}"
    );
    // already in auto: /auto says so instead of opening the dialog again
    app.mode = "auto".into();
    app.run_slash("/auto", &mut serve);
    assert!(app.full_access.is_none());
    assert!(app.lines.iter().any(|l| l.text.contains("已经是完全放行")));
}

#[test]
fn commit_push_and_commit_pr_send_their_preset_prompt() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/commit-push", &mut serve);
    assert!(app.busy, "a turn starts, like a typed prompt");
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "prompt");
    let text = sent["text"].as_str().unwrap();
    assert!(text.starts_with("(/commit-push) Commit the current changes and push this branch."));
    // the rules that make it safe to run on a shared checkout
    for rule in [
        "git log --oneline",
        "git add <paths>",
        "never `git add -A`",
        "Never force-push",
        "Stay on the current branch",
        "中文 history",
    ] {
        assert!(text.contains(rule), "missing: {rule}");
    }
    assert!(
        !text.contains("gh pr create"),
        "no pull request from /commit-push"
    );
    // shown as the user's line: the short label — the model still gets the full preset
    assert!(
        app.lines
            .iter()
            .any(|l| l.tone == Tone::User && l.text.contains("/commit-push"))
    );
    assert!(
        !app.lines
            .iter()
            .any(|l| l.tone == Tone::User && l.text.contains("粘贴")),
        "not the whole preset"
    );
    assert_eq!(app.current_prompt.as_deref(), Some("/commit-push"));

    app.busy = false;
    app.run_slash("/commit-pr", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[1]).unwrap();
    let text = sent["text"].as_str().unwrap();
    assert!(text.starts_with("(/commit-pr) Commit the current changes and open a pull request"));
    for rule in [
        "gh pr create",
        "default branch",
        "PULL_REQUEST_TEMPLATE",
        "Never force-push",
        "install nothing",
        "Never merge",
    ] {
        assert!(text.contains(rule), "missing: {rule}");
    }
    // extra words are not an error: the command ignores them
    app.busy = false;
    app.run_slash("/commit-push now", &mut serve);
    assert_eq!(serve.sent.len(), 3);
}

#[test]
fn mode_picker_lists_all_modes_and_full_access_needs_the_risk_ack() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.mode = "ask".into();
    app.run_slash("/mode", &mut serve);
    let picker = app.picker.as_ref().expect("bare /mode opens the picker");
    assert_eq!(picker.kind, PickerKind::Mode);
    let ids: Vec<&str> = picker.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, vec!["plan", "confirm", "ask", "auto", "readonly"]);
    assert!(
        picker.items.iter().find(|i| i.id == "ask").unwrap().current,
        "ask is current"
    );
    assert!(
        !picker
            .items
            .iter()
            .find(|i| i.id == "auto")
            .unwrap()
            .current
    );

    // picking a normal mode sends set_mode and drops the picker
    fn pick(app: &mut App, serve: &mut Serve, id: &str) {
        let i = app
            .picker
            .as_ref()
            .unwrap()
            .items
            .iter()
            .position(|x| x.id == id)
            .unwrap();
        app.picker.as_mut().unwrap().sel = i;
        app.accept_picker(serve);
    }
    pick(&mut app, &mut serve, "confirm");
    assert!(app.picker.is_none());
    let sent: String = serve.sent.concat();
    assert!(
        sent.contains("\"set_mode\"") && sent.contains("\"confirm\""),
        "{sent}"
    );

    // picking full access opens the acknowledgement, nothing sent yet
    serve.sent.clear();
    app.run_slash("/mode", &mut serve);
    pick(&mut app, &mut serve, "auto");
    assert!(app.full_access == Some(false), "dialog open, unchecked");
    assert!(
        !serve.sent.concat().contains("set_mode"),
        "nothing sent yet"
    );

    // Enter without the checkbox is refused
    app.key(KeyCode::Enter.into(), &mut serve);
    assert!(app.full_access.is_some());
    assert!(!serve.sent.concat().contains("set_mode"));

    // space checks the box, Enter enables
    app.key(KeyCode::Char(' ').into(), &mut serve);
    assert_eq!(app.full_access, Some(true));
    app.key(KeyCode::Enter.into(), &mut serve);
    assert!(app.full_access.is_none());
    let sent: String = serve.sent.concat();
    assert!(
        sent.contains("\"set_mode\"") && sent.contains("\"auto\""),
        "{sent}"
    );

    // typed /mode auto goes through the same acknowledgement
    serve.sent.clear();
    app.run_slash("/mode auto", &mut serve);
    assert!(app.full_access == Some(false));
    assert!(!serve.sent.concat().contains("set_mode"));
    app.key(KeyCode::Esc.into(), &mut serve);
    assert!(app.full_access.is_none(), "esc cancels");

    // picking plan turns plan on
    app.run_slash("/mode", &mut serve);
    pick(&mut app, &mut serve, "plan");
    assert!(serve.sent.concat().contains("set_plan"));
}
