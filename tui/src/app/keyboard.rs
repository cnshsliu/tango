use super::*;

impl App {
    pub(super) fn move_input_vertical(&mut self, down: bool) {
        let mut lines = Vec::new();
        let mut start = 0;
        for (index, c) in self.input.iter().enumerate() {
            if *c == '\n' {
                lines.push((start, index));
                start = index + 1;
            }
        }
        lines.push((start, self.input.len()));
        let Some(current) = lines
            .iter()
            .position(|(start, end)| self.cursor >= *start && self.cursor <= *end)
        else {
            return;
        };
        let target = if down {
            if current + 1 >= lines.len() {
                return;
            }
            current + 1
        } else {
            if current == 0 {
                return;
            }
            current - 1
        };
        let (start, _) = lines[current];
        let before_cursor = self.input[start..self.cursor].iter().collect::<String>();
        let column = display_width(&before_cursor);
        let (target_start, target_end) = lines[target];
        let mut target_cursor = target_end;
        let mut width = 0;
        for index in target_start..target_end {
            let char_width = display_width(&self.input[index].to_string());
            if width + char_width > column {
                target_cursor = index;
                break;
            }
            width += char_width;
            target_cursor = index + 1;
        }
        self.cursor = target_cursor;
        self.snap_cursor_to_paste_boundary();
    }

    /// Vertical movement lands on a raw column, which can fall inside a collapsed
    /// paste; pastes are atomic, so rest on the leading edge.
    pub(super) fn snap_cursor_to_paste_boundary(&mut self) {
        if let Some(paste) = self
            .pastes
            .iter()
            .find(|paste| self.cursor > paste.start && self.cursor < paste.end)
        {
            self.cursor = paste.start;
        }
    }

    pub(super) fn normal_edit(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Char('h') => self.move_input_cursor(true),
            KeyCode::Char('l') => self.move_input_cursor(false),
            KeyCode::Char('0') => self.cursor = 0,
            KeyCode::Char('$') => self.cursor = self.input.len(),
            KeyCode::Char('x') if self.cursor < self.input.len() => {
                self.delete_input();
                self.refresh_popup();
            }
            KeyCode::Char('i') => self.edit_mode = EditMode::Insert,
            KeyCode::Char('a') => {
                self.cursor = min(self.cursor + 1, self.input.len());
                self.edit_mode = EditMode::Insert;
            }
            KeyCode::Char('I') => {
                self.cursor = 0;
                self.edit_mode = EditMode::Insert;
            }
            KeyCode::Char('A') => {
                self.cursor = self.input.len();
                self.edit_mode = EditMode::Insert;
            }
            KeyCode::Char('j') => self.move_input_vertical(true),
            KeyCode::Char('k') => self.move_input_vertical(false),
            KeyCode::Char(':') => self.vim_command = Some(String::new()),
            KeyCode::Char('/') | KeyCode::Char('@') => {
                self.edit_mode = EditMode::Insert;
                return false;
            }
            KeyCode::Enter => return false,
            _ => {}
        }
        true
    }

    pub(super) fn vim_command_key(&mut self, code: KeyCode) -> Option<bool> {
        self.vim_command.as_ref()?;
        Some(match code {
            KeyCode::Char(c) => {
                self.vim_command.as_mut().unwrap().push(c);
                false
            }
            KeyCode::Backspace => {
                let command = self.vim_command.as_mut().unwrap();
                if command.is_empty() {
                    self.vim_command = None;
                } else {
                    command.pop();
                }
                false
            }
            KeyCode::Esc => {
                self.vim_command = None;
                false
            }
            KeyCode::Enter => {
                let command = self.vim_command.take().unwrap();
                match command.as_str() {
                    "wq" | "wqa" => true,
                    _ => {
                        self.push(
                            tr!("不支持的 Vim 命令 :{command} · 使用 :wq、:wqa 或 alt+s"
                                | "Unsupported Vim command :{command} · use :wq, :wqa or alt+s"),
                            Tone::Error,
                        );
                        false
                    }
                }
            }
            _ => false,
        })
    }

    pub(super) fn key(&mut self, k: crossterm::event::KeyEvent, serve: &mut Serve) {
        // any key may edit the input, which would make the display indices stale
        self.input_sel = None;
        // …and retires the selection's "发送到输入框" affordance with it
        self.sel_send = None;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        // any other key cancels a pending "press Ctrl+C again to exit"
        let exit_armed = self.exit_armed.take();
        if self.viewer.is_some() {
            // Ctrl+C always remains a safe interrupt even when the action is remapped —
            // and even while a viewer (e.g. an in-flight /btw answer) has the keys
            if self.busy && self.keys.matches(Action::Interrupt, k) {
                serve.notify(json!({ "cmd": "interrupt" }));
                self.note_queue_kept();
                self.note_interrupt_requested();
                return;
            }
            if ctrl && k.code == KeyCode::Char('e') {
                let viewer = self.viewer.clone().unwrap();
                if viewer.read_only {
                    self.push(t("该查看器为只读", "This viewer is read-only"), Tone::Muted);
                    return;
                }
                if let Some(editor) = self.detect_nvim() {
                    self.launch_nvim(editor, viewer, false);
                } else {
                    self.push(
                        t(
                            "未检测到 Neovim，继续使用内置查看器",
                            "Neovim not found; the built-in viewer stays",
                        ),
                        Tone::Muted,
                    );
                }
                return;
            }
            if ctrl && k.code == KeyCode::Char('t') {
                self.viewer = None;
                return;
            }
            if self.viewer.as_ref().unwrap().search_input {
                let viewer = self.viewer.as_mut().unwrap();
                match k.code {
                    KeyCode::Esc => viewer.cancel_search(),
                    KeyCode::Enter => viewer.accept_search(),
                    KeyCode::Backspace => viewer.search_backspace(),
                    KeyCode::Char(c) if !ctrl => viewer.search_push(c),
                    _ => {}
                }
                return;
            }
            if !ctrl && matches!(k.code, KeyCode::Char('y') | KeyCode::Char('c')) {
                let text = self.viewer.as_ref().unwrap().text.clone();
                let result = self.copy_to_clipboard(&text);
                match result {
                    Ok(()) => {
                        let n = text.chars().count();
                        self.toast(tr!(
                            "已复制 {n} 个字符到剪贴板" | "Copied {n} characters to the clipboard"
                        ));
                    }
                    Err(error) => self.push(
                        tr!("复制失败：{error}" | "Copy failed: {error}"),
                        Tone::Error,
                    ),
                }
                return;
            }
            if k.code == KeyCode::Esc
                || k.code == KeyCode::Char('q')
                || self.keys.matches(Action::ExpandTools, k)
            {
                self.viewer = None;
                return;
            }
            let viewer = self.viewer.as_mut().unwrap();
            match k.code {
                // search lives in the transcript; elsewhere '/' would open an invisible
                // search row that swallows keys
                KeyCode::Char('/') if viewer.transcript => viewer.start_search(),
                KeyCode::Char('n') => viewer.next_match(true),
                KeyCode::Char('N') => viewer.next_match(false),
                KeyCode::Char('{') => viewer.next_prompt(false),
                KeyCode::Char('}') => viewer.next_prompt(true),
                KeyCode::Up | KeyCode::Char('k') => viewer.scroll_by(-1, viewer.max_scroll),
                KeyCode::Down | KeyCode::Char('j') => viewer.scroll_by(1, viewer.max_scroll),
                KeyCode::PageUp => viewer.scroll_by(-10, viewer.max_scroll),
                KeyCode::PageDown => viewer.scroll_by(10, viewer.max_scroll),
                KeyCode::Home => viewer.home(),
                KeyCode::End => viewer.end(viewer.max_scroll),
                _ => {}
            }
            return;
        }
        // masked secret prompt grabs the keyboard: the value is never echoed, stored in the
        // transcript or shown in any pane
        if self.secret.is_some() {
            match k.code {
                KeyCode::Esc => self.cancel_secret(serve),
                KeyCode::Enter => self.submit_secret(serve),
                KeyCode::Backspace => {
                    if let Some(s) = self.secret.as_mut() {
                        s.value.pop();
                    }
                }
                KeyCode::Char(c)
                    if !ctrl && !k.modifiers.contains(KeyModifiers::ALT) =>
                {
                    if let Some(s) = self.secret.as_mut() {
                        s.value.push(c);
                    }
                }
                _ => {}
            }
            return;
        }
        // the full-access acknowledgement grabs the keyboard (zcode: the confirm
        // button stays disabled until "我已了解风险" is checked)
        if self.full_access.is_some() {
            match k.code {
                KeyCode::Char(' ') | KeyCode::Enter if k.code == KeyCode::Char(' ') => {
                    self.full_access = self.full_access.map(|v| !v);
                }
                KeyCode::Enter => {
                    if self.full_access == Some(true) {
                        self.full_access = None;
                        let id =
                            serve.command("set_mode", vec![("mode", Value::String("auto".into()))]);
                        self.pending.push((id, Pending::Mode));
                    } else {
                        self.toast(t(
                            "先按空格勾选「我已了解风险」",
                            "Tick “I understand the risks” with space first",
                        ));
                    }
                }
                KeyCode::Esc => self.full_access = None,
                _ => {}
            }
            return;
        }
        // permission modal grabs the keyboard
        if self.permission.is_some() {
            match k.code {
                // scroll the command preview — reading is never answering
                KeyCode::Up => {
                    if let Some(p) = self.permission.as_ref() {
                        let total = wrap_chat_rows(&[p.detail.clone()], self.perm_wrap_w).len();
                        let max_scroll = total.saturating_sub(PERM_PREVIEW_ROWS);
                        self.perm_scroll = self.perm_scroll.saturating_sub(1).min(max_scroll);
                    }
                }
                KeyCode::Down => {
                    if let Some(p) = self.permission.as_ref() {
                        let total = wrap_chat_rows(&[p.detail.clone()], self.perm_wrap_w).len();
                        let max_scroll = total.saturating_sub(PERM_PREVIEW_ROWS);
                        self.perm_scroll = (self.perm_scroll + 1).min(max_scroll);
                    }
                }
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    self.answer(serve, true)
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => self.answer(serve, false),
                // always: persist allow rules for THIS call — what 始终允许 promises
                // — then allow it. (It used to flip the whole session to /mode auto:
                // broader than the user meant, and remembered nothing past exit.)
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    // every `; && || |` segment gets its rule, or a risky tail the first
                    // rule does not cover would ask again next time ("a" that never sticks)
                    let rules: Vec<String> = self
                        .permission
                        .as_ref()
                        .map(Self::always_rules)
                        .unwrap_or_default();
                    for rule in &rules {
                        let id = serve.command(
                            "permissions_add",
                            vec![("rule", Value::String(rule.clone()))],
                        );
                        self.pending.push((
                            id,
                            if rule == &rules[0] {
                                Pending::PermissionsAdd
                            } else {
                                Pending::PermissionsAddQuiet
                            },
                        ));
                    }
                    self.answer(serve, true);
                }
                // g: the same rules, saved globally — ~/.tango/config.json, so every
                // project stops asking, not only this one
                KeyCode::Char('g') | KeyCode::Char('G') => {
                    let rules: Vec<String> = self
                        .permission
                        .as_ref()
                        .map(Self::always_rules)
                        .unwrap_or_default();
                    for rule in &rules {
                        let id = serve.command(
                            "permissions_add",
                            vec![
                                ("rule", Value::String(rule.clone())),
                                ("scope", Value::String("global".into())),
                            ],
                        );
                        self.pending.push((
                            id,
                            if rule == &rules[0] {
                                Pending::PermissionsAddGlobal
                            } else {
                                Pending::PermissionsAddQuiet
                            },
                        ));
                    }
                    self.answer(serve, true);
                }
                // copy the pending command to the clipboard without answering
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    if let Some(p) = self.permission.as_ref() {
                        let text = format!("{} {}", p.name, p.detail);
                        match self.copy_to_clipboard(&text) {
                            Ok(()) => self.toast(t(
                                "命令已复制（y/n/a 待选）",
                                "Command copied (y/n/a still waiting)",
                            )),
                            Err(e) => {
                                self.push(tr!("复制失败：{e}" | "Copy failed: {e}"), Tone::Error)
                            }
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        // typing wins over the manager: the manager holds the keys only while the box is
        // empty and the turn is not running (a queueing Enter sends from the box, and a
        // mid-turn Enter queues — neither may be eaten). Otherwise: q esc, d/e/a/c, j/k,
        // m act on rows, 1–9 jump, arrows pick; every other character — or anything with
        // a draft already in the box — closes it and reaches the box, so a draft can be
        // started while the queue list is open. insert_char / backspace_input step it
        // aside for whatever reaches them.
        let busy_enter_queues = self.busy && !self.input.is_empty();
        if self.queue_manage
            && !ctrl
            && k.modifiers.is_empty()
            && (!self.input.is_empty()
                || busy_enter_queues
                || !matches!(
                    k.code,
                    KeyCode::Char('q')
                        | KeyCode::Char('d')
                        | KeyCode::Char('e')
                        | KeyCode::Char('a')
                        | KeyCode::Char('c')
                        | KeyCode::Char('j')
                        | KeyCode::Char('k')
                        | KeyCode::Char('m')
                        | KeyCode::Char('1'..='9')
                        | KeyCode::Enter
                        | KeyCode::Esc
                        | KeyCode::Up
                        | KeyCode::Down
                        | KeyCode::Delete
                        | KeyCode::Backspace
                ))
        {
            self.queue_manage = false;
            self.queue_buttons.clear();
        }
        if self.queue_manage && !ctrl && self.queue_key(serve, k) {
            // the manager holds the keys while it is up (`/` is the exception)
            return;
        }
        if self.todo_manage && !ctrl && self.todo_key(serve, k) {
            // modal like /queue: its keys never reach the input box (`/` is the exception)
            return;
        }
        if self.problems_manage && !ctrl && self.problems_key(k) {
            // the manager holds the keys while it is up (`/` is the exception)
            return;
        }
        if self.background_manage && !ctrl && self.background_key(serve, k) {
            // the Background Center holds the keys while it is up (`/` is the exception)
            return;
        }
        // the choices panel navigates only when the input is empty — typing wins
        if self.choices.is_some()
            && !self.choices_collapsed
            && self.input.is_empty()
            && !self.queue_manage
            && !self.todo_manage
            && !self.problems_manage
            && !self.background_manage
        {
            match k.code {
                KeyCode::Up => {
                    if let Some(c) = self.choices.as_mut() {
                        c.sel = c.sel.saturating_sub(1);
                    }
                    return;
                }
                KeyCode::Down => {
                    if let Some(c) = self.choices.as_mut() {
                        // + 1: the built-in explain row is selectable too
                        c.sel = (c.sel + 1).min(c.options.len());
                    }
                    return;
                }
                KeyCode::Enter => {
                    let sel = self.choices.as_ref().map(|c| c.sel).unwrap_or(0);
                    self.pick_choice(serve, sel);
                    return;
                }
                // Esc closes the panel first, even mid-turn; the next Esc interrupts
                KeyCode::Esc => {
                    self.choices_collapsed = true;
                    return;
                }
                // tab = amend: the options are suggestions, the user's own words win
                KeyCode::Tab => {
                    let lead = self
                        .choices
                        .as_ref()
                        .map(|c| Self::panel_lead(c, self.chat_language()))
                        .unwrap_or_default();
                    self.input = lead.chars().collect();
                    self.cursor = self.input.len();
                    self.choices_collapsed = true;
                    return;
                }
                _ => {}
            }
        }
        // on the 下一步 panel a digit picks its row at once, busy or not (the reply
        // queues like any prompt); other panels take a number + Enter
        if let Some(d) = k.code.as_char()
            && k.modifiers.is_empty()
            && !self.choices_collapsed
            && self.input.is_empty()
            && let Some(c) = &self.choices
            && c.quick
            && d.is_ascii_digit()
            && let Some(n) = d.to_digit(10).map(|x| x as usize)
            && (1..=c.options.len()).contains(&n)
        {
            self.pick_choice(serve, n - 1);
            return;
        }
        // a lone option number + Enter picks it ("3" would otherwise go out as a prompt)
        if k.code == KeyCode::Enter
            && k.modifiers.is_empty()
            && !self.busy
            && !self.choices_collapsed
            && !self.queue_manage
            && !self.todo_manage
            && !self.problems_manage
            && !self.background_manage
            && let Some(c) = &self.choices
            && let Ok(n) = self
                .input
                .iter()
                .collect::<String>()
                .trim()
                .parse::<usize>()
        {
            // the built-in explain row is one past the model's options (not on suggest panels)
            let rows =
                c.options.len() + usize::from(c.suggest.is_none() && !c.predicted && !c.quick);
            if (1..=rows).contains(&n) {
                self.clear_input();
                self.pick_choice(serve, n - 1);
                return;
            }
        }
        // the panel's own-answer line: text that is not an option number is the user's own
        // answer, and Enter sends it at once — Tab's lead-in goes in front so the model gets
        // the words alone. The panel steps aside first; during a running turn the usual Enter
        // rules (queue, auto append) take it from there, exactly as after Tab.
        if k.code == KeyCode::Enter
            && k.modifiers.is_empty()
            && !self.input.is_empty()
            && self.own_answer_focused()
            && !self.queue_manage
            && !self.todo_manage
            && !self.problems_manage
            && !self.background_manage
            && self.popup.is_none()
            && self.picker.is_none()
            && self.viewer.is_none()
            && let Some(c) = &self.choices
        {
            let lead = Self::panel_lead(c, self.chat_language());
            let typed: String = self.input.iter().collect();
            // "1 <supplement>": the picked option's label goes with the user's words in
            // one prompt (a lone number was already handled above; anything else is the
            // user's own answer, sent as typed)
            let body = match Self::choice_with_note(&typed, c) {
                Some((idx, note)) => format!("{}\n{}", c.options[idx].label, note),
                None => typed,
            };
            let mut text: Vec<char> = lead.chars().collect();
            text.extend(body.chars());
            self.input = text;
            self.cursor = self.input.len();
            self.input_sel = None;
            self.choices_collapsed = true;
            if !self.busy {
                self.send_prompt(serve);
                return;
            }
        }
        if ctrl
            && k.code == KeyCode::Char('t')
            && !self
                .picker
                .as_ref()
                .is_some_and(|p| p.kind == PickerKind::Session)
        {
            self.open_transcript();
            return;
        }
        if ctrl && k.code == KeyCode::Char('p') && self.viewer.is_none() {
            self.open_command_palette();
            return;
        }
        // Shift+Tab steps to the next mode at once, no dialog: ask → plan → confirm → readonly
        // → ask. (A click on the footer's shift+tab hint opens the mode picker instead.)
        if k.code == KeyCode::BackTab
            && self.picker.is_none()
            && self.popup.is_none()
            && self.viewer.is_none()
        {
            self.cycle_mode(serve);
            return;
        }
        if ctrl && k.code == KeyCode::Char('r') && self.picker.is_none() && self.popup.is_none() {
            self.open_prompt_history();
            return;
        }
        // Ctrl+S parks the draft in the stash, Alt+S sends it (or queues it while a turn runs);
        // both are `keys` actions (stash, send), so either can be moved
        if self.keys.matches(Action::Stash, k) && self.picker.is_none() && self.popup.is_none() {
            self.toggle_draft_stash();
            return;
        }
        if self.keys.matches(Action::Send, k) && self.picker.is_none() && self.popup.is_none() {
            if self.busy && !self.input.is_empty() {
                let (text, images) = self.take_submission();
                let choice = self.choice_for_reply(&text);
                let draft = self.take_history_draft();
                self.clear_input();
                self.local_queue.push(QueuedPrompt {
                    text: text.clone(),
                    images,
                    label: None,
                    choice,
                    todo: None,
                });
                self.restore_draft(draft);
                // a new arrival shows the expanded list, like every other queueing path
                self.open_queue_on_arrival();
                // the manager is the queue surface; no redundant chat line
            } else if self.busy {
                self.push(
                    t(
                        "输入为空 — 没有可排队的内容",
                        "The input is empty — nothing to queue",
                    ),
                    Tone::Muted,
                );
            } else {
                self.send_prompt(serve);
            }
            return;
        }
        // control keys (notably ctrl+c) must fall through to the interrupt handling
        // even while a ':' command line is open
        if !ctrl && let Some(send) = self.vim_command_key(k.code) {
            if send {
                if self.busy {
                    self.push(
                        t("[已排队 — ctrl+c 中断]", "[queued — ctrl+c interrupts]"),
                        Tone::Muted,
                    );
                } else {
                    self.send_prompt(serve);
                }
            }
            return;
        }
        if ctrl && k.code == KeyCode::End {
            self.jump_to_bottom();
            return;
        }
        if self.keys.matches(Action::ExpandTools, k) {
            self.open_latest_viewer();
            return;
        }
        // Ctrl+C always remains a safe interrupt even when the action is remapped.
        // the prompt menu grabs number keys; anything else closes it first
        if self.prompt_menu.is_some() {
            match k.code {
                KeyCode::Up => {
                    self.prompt_menu_sel = self.prompt_menu_sel.saturating_sub(1);
                    return;
                }
                KeyCode::Down => {
                    self.prompt_menu_sel = (self.prompt_menu_sel + 1).min(5);
                    return;
                }
                KeyCode::Enter => {
                    match self.prompt_menu_sel {
                        0 => self.prompt_menu_copy(serve),
                        1 => self.prompt_menu_edit(serve),
                        2 => self.prompt_menu_resend(serve),
                        3 => self.prompt_menu_quote(),
                        4 => self.prompt_menu_cut_context(serve),
                        _ => self.prompt_menu_rewind(serve),
                    }
                    return;
                }
                KeyCode::Char('1') => {
                    self.prompt_menu_copy(serve);
                    return;
                }
                KeyCode::Char('2') => {
                    self.prompt_menu_edit(serve);
                    return;
                }
                KeyCode::Char('3') => {
                    self.prompt_menu_resend(serve);
                    return;
                }
                KeyCode::Char('4') => {
                    self.prompt_menu_quote();
                    return;
                }
                KeyCode::Char('5') => {
                    self.prompt_menu_cut_context(serve);
                    return;
                }
                KeyCode::Char('6') => {
                    self.prompt_menu_rewind(serve);
                    return;
                }
                KeyCode::Esc => {
                    self.prompt_menu = None;
                    return;
                }
                _ => {
                    self.prompt_menu = None; // close, then handle the key normally
                }
            }
        }
        // alt+e: edit the last prompt — interrupt + rewind + preload, two presses
        // because the rewind also rolls back code
        if self.keys.matches(Action::FoldTurn, k) && self.picker.is_none() && self.popup.is_none() {
            self.toggle_turn_fold();
            return;
        }
        if self.keys.matches(Action::FoldRun, k) && self.picker.is_none() && self.popup.is_none() {
            self.toggle_last_run();
            return;
        }
        if self.keys.matches(Action::EditLast, k) {
            if self.editlast_armed {
                self.editlast_armed = false;
                let id = serve.command("editlast", vec![]);
                self.pending.push((id, Pending::EditLast));
                self.push(
                    t(
                        "⟲ 打断并回滚上一句中 …",
                        "⟲ Interrupting and rewinding to before your last prompt …",
                    ),
                    Tone::Muted,
                );
            } else {
                self.editlast_armed = true;
                self.push(
                    t("⚠ editlast：将打断当前回合并把对话与代码回滚到上一句之前，原文载入输入框 · 再按一次执行 · esc 取消", "⚠ editlast: interrupts the current turn and rewinds the conversation and the code to before your last prompt, which goes back into the input box · press again to do it · esc cancels")
                        .to_string(),
                    Tone::Warning,
                );
            }
            return;
        }
        // ctrl+c is two-stage: a non-empty input is cleared first; only an empty
        // input lets it (or Esc) interrupt the running turn
        // an open picker or popup takes Esc first (closing it); Ctrl+C still interrupts
        let interrupt_key =
            (k.code == KeyCode::Esc && self.picker.is_none() && self.popup.is_none())
                || (self.keys.matches(Action::Interrupt, k) && self.input.is_empty());
        if self.busy && interrupt_key {
            serve.notify(json!({ "cmd": "interrupt" }));
            self.note_queue_kept();
            self.note_interrupt_requested();
            return;
        }
        // the picker grabs navigation keys while it is open
        if self.picker.is_some() {
            let scoped = self
                .picker
                .as_ref()
                .is_some_and(|p| Picker::session_scoped(p.kind));
            match k.code {
                // ctrl+a/ctrl+b toggle the project/branch filters (session pickers); the
                // manager re-fetches the list with the new scope
                KeyCode::Char('a') if ctrl && scoped => {
                    if let Some(p) = self.picker.as_mut() {
                        p.all_projects = !p.all_projects;
                        p.sel = 0;
                    }
                    if self.picker.as_ref().is_some_and(|p| p.kind == PickerKind::Session) {
                        self.request_sessions(serve, 0, false);
                    }
                    return;
                }
                KeyCode::Char('b') if ctrl && scoped => {
                    if let Some(p) = self.picker.as_mut() {
                        p.branch_only = !p.branch_only;
                        p.sel = 0;
                    }
                    if self.picker.as_ref().is_some_and(|p| p.kind == PickerKind::Session) {
                        self.request_sessions(serve, 0, false);
                    }
                    return;
                }
                // the session manager (the /resume panel): filters, detail, marks, trash,
                // bulk and undo — every action is a ctrl combo so plain letters still filter
                KeyCode::Char(c)
                    if ctrl
                        && c != 'r'
                        && scoped
                        && self.picker.as_ref().is_some_and(|p| {
                            p.kind == PickerKind::Session
                                && p.renaming.is_none()
                                && p.tagging.is_none()
                        }) =>
                {
                    let id = self
                        .picker
                        .as_ref()
                        .and_then(|p| p.selected_item().map(|i| i.id));
                    let in_trash = self
                        .picker
                        .as_ref()
                        .is_some_and(|p| p.session_state == "trash");
                    match c {
                        // ctrl+l: idle threshold — off → 1 → 3 → 7 → 14 → 30 → 90 → off
                        'l' => {
                            const STEPS: [u64; 7] = [0, 1, 3, 7, 14, 30, 90];
                            let cur =
                                self.picker.as_ref().and_then(|p| p.session_idle).unwrap_or(0);
                            let next = *STEPS.iter().find(|s| **s > cur).unwrap_or(&0);
                            if let Some(p) = self.picker.as_mut() {
                                p.session_idle = (next != 0).then_some(next);
                                p.sel = 0;
                                p.bulk_armed = false;
                            }
                            self.request_sessions(serve, 0, false);
                        }
                        // ctrl+f: state — open → live → archived → trash → open
                        'f' => {
                            const STATES: [&str; 4] = ["", "live", "archived", "trash"];
                            let cur = self
                                .picker
                                .as_ref()
                                .map(|p| p.session_state.clone())
                                .unwrap_or_default();
                            let i = STATES.iter().position(|s| *s == cur).unwrap_or(0);
                            let next = STATES[(i + 1) % STATES.len()].to_string();
                            if let Some(p) = self.picker.as_mut() {
                                p.session_state = next;
                                p.sel = 0;
                                p.bulk_armed = false;
                                p.purge_armed = None;
                            }
                            self.request_sessions(serve, 0, false);
                        }
                        // ctrl+s: sort — activity → created → messages → cost
                        's' => {
                            const SORTS: [&str; 4] =
                                ["activity", "created", "messages", "cost"];
                            let cur = self
                                .picker
                                .as_ref()
                                .map(|p| p.session_sort.clone())
                                .unwrap_or_default();
                            let i = SORTS.iter().position(|s| *s == cur).unwrap_or(0);
                            let next = SORTS[(i + 1) % SORTS.len()].to_string();
                            if let Some(p) = self.picker.as_mut() {
                                p.session_sort = next;
                                p.sel = 0;
                            }
                            self.request_sessions(serve, 0, false);
                        }
                        // ctrl+v: the detail pane (read-only viewer; ctrl+o is ExpandTools)
                        'v' => {
                            if let Some(id) = id {
                                let rid = serve.command(
                                    "session_detail",
                                    vec![("session", Value::String(id))],
                                );
                                self.pending.push((rid, Pending::SessionDetail));
                            }
                        }
                        // ctrl+d: archive / unarchive the highlighted session
                        'd' => {
                            if let Some(id) = id {
                                let archived = self
                                    .picker
                                    .as_ref()
                                    .and_then(|p| p.session_rows.get(&id))
                                    .is_some_and(|r| r["archived"] == json!(true));
                                let rid = serve.command(
                                    "session_archive",
                                    vec![
                                        ("session", Value::String(id)),
                                        ("archived", Value::Bool(!archived)),
                                    ],
                                );
                                self.pending.push((rid, Pending::SessionOp));
                            }
                        }
                        // ctrl+t: edit the tags — the query starts with the current ones
                        // (space- or comma-separated); Enter saves, empty clears
                        't' => {
                            if let Some(id) = id {
                                let existing = self
                                    .picker
                                    .as_ref()
                                    .and_then(|p| p.session_rows.get(&id))
                                    .and_then(|r| r["tags"].as_array())
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(|t| t.as_str())
                                            .collect::<Vec<_>>()
                                            .join(" ")
                                    })
                                    .unwrap_or_default();
                                if let Some(p) = self.picker.as_mut() {
                                    p.tagging = Some(id);
                                    p.query = existing;
                                    p.sel = 0;
                                }
                            }
                        }
                        // ctrl+k: pin / unpin
                        'k' => {
                            if let Some(id) = id {
                                let pinned = self
                                    .picker
                                    .as_ref()
                                    .and_then(|p| p.session_rows.get(&id))
                                    .is_some_and(|r| r["pinned"] == json!(true));
                                let rid = serve.command(
                                    "session_pin",
                                    vec![
                                        ("session", Value::String(id)),
                                        ("pinned", Value::Bool(!pinned)),
                                    ],
                                );
                                self.pending.push((rid, Pending::SessionOp));
                            }
                        }
                        // ctrl+x: move to the recycle bin (in the trash view: delete it for good)
                        'x' => {
                            if let Some(id) = id {
                                let rid = if in_trash {
                                    serve.command(
                                        "session_purge",
                                        vec![("sessions", json!([id])), ("fromTrash", json!(true))],
                                    )
                                } else {
                                    serve.command(
                                        "session_trash",
                                        vec![("sessions", json!([id]))],
                                    )
                                };
                                self.pending.push((rid, Pending::SessionOp));
                            }
                        }
                        // ctrl+e: permanent delete — the first press arms, the second deletes
                        'e' => {
                            if let Some(id) = id {
                                let armed = self
                                    .picker
                                    .as_ref()
                                    .and_then(|p| p.purge_armed.clone())
                                    .as_deref()
                                    == Some(id.as_str());
                                if armed {
                                    let rid = serve.command(
                                        "session_purge",
                                        vec![
                                            ("sessions", json!([id])),
                                            ("fromTrash", json!(in_trash)),
                                        ],
                                    );
                                    self.pending.push((rid, Pending::SessionOp));
                                } else {
                                    if let Some(p) = self.picker.as_mut() {
                                        p.purge_armed = Some(id.clone());
                                    }
                                    self.push(
                                        tr!(
                                            "⚠ 再按一次 ctrl+e 永久删除 {}（不可恢复）" | "⚠ Press ctrl+e again to permanently delete {} (cannot be undone)",
                                            short_session(&id)
                                        ),
                                        Tone::Warning,
                                    );
                                }
                            }
                        }
                        // ctrl+u: in the trash view, put the highlighted one back
                        'u' => {
                            if in_trash && let Some(id) = id {
                                let rid = serve.command(
                                    "session_restore",
                                    vec![("session", Value::String(id))],
                                );
                                self.pending.push((rid, Pending::SessionOp));
                            }
                        }
                        // ctrl+z: undo the last trash / archive operation
                        'z' => {
                            let rid = serve.command("session_undo", vec![]);
                            self.pending.push((rid, Pending::SessionOp));
                        }
                        // ctrl+y: copy the full id
                        'y' => {
                            if let Some(id) = id {
                                match self.copy_to_clipboard(&id) {
                                    Ok(()) => self.push(
                                        tr!("📋 已复制 {id8}" | "📋 Copied {id8}", id8 = short_session(&id)),
                                        Tone::Muted,
                                    ),
                                    Err(e) => self.push(format!("clipboard: {e}"), Tone::Error),
                                }
                            }
                        }
                        // ctrl+g: bulk on the current filter — first press shows the plan, the
                        // second confirms (trash, or purge in the trash view)
                        'g' => {
                            let armed = self.picker.as_ref().is_some_and(|p| p.bulk_armed);
                            let action = if in_trash { "purge" } else { "trash" };
                            let p = self.picker.as_ref();
                            let state = p.map(|p| p.session_state.clone()).unwrap_or_default();
                            let cwd = p
                                .map(|p| {
                                    if p.all_projects {
                                        String::new()
                                    } else {
                                        p.cwd_filter()
                                    }
                                })
                                .unwrap_or_default();
                            let branch = p
                                .map(|p| {
                                    if p.branch_only {
                                        p.branch_filter()
                                    } else {
                                        String::new()
                                    }
                                })
                                .unwrap_or_default();
                            let search = p.map(|p| p.query.trim().to_string()).unwrap_or_default();
                            let idle = p.and_then(|p| p.session_idle);
                            let mut args = App::sessions_args(
                                1,
                                0,
                                idle,
                                &state,
                                "",
                                Some(&cwd),
                                Some(&branch),
                                Some(&search),
                            );
                            args.retain(|(k, _)| *k != "limit" && *k != "offset" && *k != "sort");
                            args.push(("action", Value::String(action.to_string())));
                            args.push(("dryRun", Value::Bool(!armed)));
                            let rid = serve.command("sessions_bulk", args);
                            self.pending.push((rid, Pending::SessionOp));
                        }
                        _ => {}
                    }
                    return;
                }
                // ctrl+r renames the highlighted session
                KeyCode::Char('r') if ctrl && scoped => {
                    if let Some(p) = self.picker.as_mut() {
                        if let Some(item) = p.selected_item() {
                            p.renaming = Some(item.id);
                            p.query.clear();
                        }
                    }
                    return;
                }
                // space previews the highlighted session in the read-only viewer
                KeyCode::Char(' ')
                    if !ctrl
                        && scoped
                        && self
                            .picker
                            .as_ref()
                            .is_some_and(|p| p.renaming.is_none() && p.tagging.is_none()) =>
                {
                    if let Some(id) = self
                        .picker
                        .as_ref()
                        .and_then(|p| p.selected_item().map(|i| i.id))
                    {
                        let rid =
                            serve.command("session_preview", vec![("session", Value::String(id))]);
                        self.pending.push((rid, Pending::SessionPreview));
                    }
                    return;
                }
                // the worktree manager: m merges the highlighted one, d removes it, n makes
                // a new one (the command is prefilled: the name is yours to type)
                KeyCode::Char('m') | KeyCode::Char('d') | KeyCode::Char('n')
                    if !ctrl
                        && self
                            .picker
                            .as_ref()
                            .is_some_and(|p| p.kind == PickerKind::Worktree) =>
                {
                    let (kind, id) = self
                        .picker
                        .as_ref()
                        .and_then(|p| p.selected_item().map(|i| (k.code, i.id.clone())))
                        .unwrap_or((k.code, String::new()));
                    if k.code == KeyCode::Char('n') {
                        self.picker = None;
                        self.input = "/worktree new ".chars().collect();
                        self.cursor = self.input.len();
                        return;
                    }
                    self.picker = None;
                    let sub = if kind == KeyCode::Char('m') {
                        "merge"
                    } else {
                        "rm"
                    };
                    self.run_slash(&format!("/worktree {sub} {id}"), serve);
                    return;
                }
                // grok's model picker: ←→ step the reasoning level of the highlighted model
                KeyCode::Left | KeyCode::Right
                    if self
                        .picker
                        .as_ref()
                        .is_some_and(|p| p.kind == PickerKind::Model) =>
                {
                    if let Some(p) = self.picker.as_mut() {
                        p.step_effort(k.code == KeyCode::Right);
                    }
                    return;
                }
                // the hygiene manager: ←→ on the threshold row steps the idle days
                KeyCode::Left | KeyCode::Right
                    if self
                        .picker
                        .as_ref()
                        .is_some_and(|p| p.kind == PickerKind::Hygiene) =>
                {
                    let sel = self.picker.as_ref().and_then(|p| p.selected_item());
                    if let Some(item) = sel
                        && let Some(days) = item.id.strip_prefix("threshold:")
                    {
                        self.hygiene_keep = Some(item.id.clone());
                        self.step_hygiene_threshold(days, k.code == KeyCode::Right, serve);
                    }
                    return;
                }
                KeyCode::Up => {
                    if let Some(p) = self.picker.as_mut() {
                        p.sel = p.sel.saturating_sub(1);
                    }
                }
                KeyCode::Down => {
                    let mut more: Option<usize> = None;
                    if let Some(p) = self.picker.as_mut() {
                        let len = p.filtered_items().len();
                        p.sel = (p.sel + 1).min(len.saturating_sub(1));
                        // the session manager pages: reaching the end of the loaded rows
                        // fetches the next page (until the server's total is reached)
                        if p.kind == PickerKind::Session
                            && p.sel + 1 >= len
                            && p.items.len() < p.session_total
                            && p.session_rows.len() < p.session_total
                        {
                            more = Some(p.items.len());
                        }
                    }
                    if let Some(offset) = more {
                        self.request_sessions(serve, offset, true);
                    }
                }
                KeyCode::Esc => {
                    self.editlast_armed = false;
                    // cancel an in-progress rename or tag edit without closing the picker
                    if let Some(p) = self.picker.as_mut()
                        && (p.renaming.take().is_some() || p.tagging.take().is_some())
                    {
                        p.query.clear();
                        return;
                    }
                    if self.picker.as_ref().map(|p| p.kind) == Some(PickerKind::NvimBackend)
                        && let Some(viewer) = self.pending_viewer.take()
                    {
                        self.viewer = Some(viewer);
                    }
                    if self.picker.as_ref().map(|p| p.kind) == Some(PickerKind::EditResolution) {
                        self.edited = None;
                    }
                    self.picker = None;
                }
                KeyCode::Enter | KeyCode::Tab => {
                    // commit a tag edit: comma- or space-separated tags; empty clears them
                    let tagging = self.picker.as_ref().and_then(|p| p.tagging.clone());
                    if let Some(session) = tagging {
                        let tags: Vec<String> = self
                            .picker
                            .as_ref()
                            .map(|p| {
                                p.query
                                    .split(|c: char| c == ',' || c.is_whitespace())
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                                    .collect()
                            })
                            .unwrap_or_default();
                        self.picker = None;
                        let rid = serve.command(
                            "session_tags",
                            vec![
                                ("session", Value::String(session)),
                                ("tags", json!(tags)),
                            ],
                        );
                        self.pending.push((rid, Pending::SessionOp));
                        return;
                    }
                    // commit a rename instead of accepting the pick
                    let rename = self.picker.as_ref().and_then(|p| p.renaming.clone());
                    if let Some(session) = rename {
                        let name = self
                            .picker
                            .as_ref()
                            .map(|p| p.query.trim().to_string())
                            .unwrap_or_default();
                        self.picker = None;
                        if !name.is_empty() {
                            serve.command(
                                "session_rename",
                                vec![
                                    ("session", Value::String(session)),
                                    ("name", Value::String(name.clone())),
                                ],
                            );
                            self.push(
                                tr!("✓ 会话已重命名：{name}" | "✓ Session renamed: {name}"),
                                Tone::Success,
                            );
                        }
                        return;
                    }
                    self.accept_picker(serve);
                }
                // number hotkeys pick at once — only for pickers with no query line, so a
                // bare digit can never be the start of a typed filter (the quick replies,
                // mode/theme/language/trust/… lists). Filterable pickers keep digits as typing.
                KeyCode::Char(c)
                    if !ctrl
                        && self.picker.as_ref().is_some_and(|p| !p.filterable())
                        && ('1'..='9').contains(&c) =>
                {
                    let idx = (c as usize) - ('1' as usize);
                    if let Some(p) = self.picker.as_mut() {
                        if idx < p.filtered_items().len() {
                            p.sel = idx;
                        }
                    }
                    self.accept_picker(serve);
                }
                _ => {
                    if let Some(p) = self.picker.as_mut() {
                        p.filter_key(k.code, ctrl);
                    }
                }
            }
            return;
        }
        // `/worktree` completes in two steps (`worktree_popup`): the subcommands, then the
        // worktrees' names. While an argument menu is open its own Tab inserts/cycles the
        // row (like /mode's); the step from the subcommand menu to the names is taken when
        // a subcommand is in the input and that menu was closed by its insert.
        if k.code == KeyCode::Tab
            && !ctrl
            && self.pastes.is_empty()
            && self.cursor == self.input.len()
            && self.popup.as_ref().is_none_or(|p| p.kind != PopKind::Arg)
            && self
                .input
                .iter()
                .collect::<String>()
                .trim_start()
                .starts_with("/worktree")
        {
            self.worktree_popup(serve);
            return;
        }
        // popup grabs navigation keys while it is open
        // /effort and /mode: Enter picks the highlighted row rather than running what is typed
        let arg_runs =
            self.popup.as_ref().is_some_and(|p| p.kind == PopKind::Arg) && self.arg_row_runs();
        if let Some(p) = &mut self.popup {
            match k.code {
                KeyCode::Up if p.sel > 0 => {
                    p.sel -= 1;
                    p.cycling = false; // the next Tab inserts the row moved to
                    return;
                }
                // the input's ↑/↓ walk the sent-prompt history, but they must not
                // reach through an open list: the history popup clamps at its
                // oldest row and the slash/File pickers ignore the arrows at their
                // edges — the input box would otherwise start its own recall under
                // the popup and swap it out
                KeyCode::Up if p.kind == PopKind::History => return,
                KeyCode::Down => {
                    p.sel = min(p.sel + 1, p.items.len().saturating_sub(1));
                    p.cycling = false;
                    return;
                }
                KeyCode::Tab | KeyCode::Right if p.kind == PopKind::Arg => {
                    self.cycle_arg(1);
                    // `/worktree`'s subcommand menu is one-shot: once a subcommand is in
                    // the input it closes, and the next Tab completes the name
                    if self.worktree_sub_menu()
                        && self
                            .input
                            .iter()
                            .collect::<String>()
                            .trim_end()
                            .split_whitespace()
                            .count()
                            >= 2
                    {
                        self.popup = None;
                    }
                    return;
                }
                KeyCode::BackTab if p.kind == PopKind::Arg => {
                    self.cycle_arg(-1);
                    return;
                }
                // Enter runs the highlighted command, typed in full or not: "/mo" ⏎ runs
                // /model, the first match (↑↓ picks another row first); Tab only completes
                KeyCode::Enter if p.kind == PopKind::Slash => {
                    self.run_popup_row(serve);
                    return;
                }
                // Enter runs the highlighted level/mode/model, typed in full or not: "/effort h" ⏎
                // sets high (what was typed, "h", is no level); "/model son" ⏎ switches to the
                // highlighted row's whole id, not to what serve makes of "son" on its own. /send
                // and /resume keep running what is typed (a message follows /send's id).
                KeyCode::Enter if p.kind == PopKind::Arg && arg_runs => {
                    self.run_arg_row(serve);
                    return;
                }
                KeyCode::Enter if p.kind == PopKind::Arg => {
                    self.popup = None;
                }
                KeyCode::Tab | KeyCode::Right if p.kind != PopKind::History => {
                    self.accept_popup();
                    return;
                }
                // the history list: Enter (or Tab) jumps to the chosen prompt; Esc just closes
                KeyCode::Enter | KeyCode::Tab if p.kind == PopKind::History => {
                    self.accept_popup();
                    return;
                }
                KeyCode::Enter if p.kind == PopKind::File => {
                    self.accept_popup();
                    return;
                }
                KeyCode::Esc => {
                    self.popup = None;
                    return;
                }
                _ => {}
            }
        }
        // the input's note goes before anything those keys mean elsewhere: Esc closes it,
        // PgUp/PgDn scroll it a page
        if self.input_note.is_some() {
            let up = self.keys.matches(Action::PageUp, k);
            let down = self.keys.matches(Action::PageDown, k);
            if k.code == KeyCode::Esc && k.modifiers == KeyModifiers::NONE {
                self.input_note = None;
                return;
            }
            if up || down {
                if let Some(note) = self.input_note.as_mut() {
                    let step = note.visible.max(1);
                    let most = note.rows.len().saturating_sub(note.visible);
                    note.scroll = if up {
                        note.scroll.saturating_sub(step)
                    } else {
                        (note.scroll + step).min(most)
                    };
                }
                return;
            }
        }
        if ctrl && k.code == KeyCode::Char('e') && self.popup.is_none() {
            self.edit_draft();
            return;
        }
        if self.vim && self.edit_mode == EditMode::Insert && k.code == KeyCode::Esc {
            self.edit_mode = EditMode::Normal;
            self.popup = None;
            self.cursor = self.cursor.saturating_sub(1);
            return;
        }
        // Ctrl+C on an empty input while idle: the first press warns on the input
        // rule, a second one within EXIT_WINDOW leaves like /exit
        if self.keys.matches(Action::Interrupt, k)
            && self.input.is_empty()
            && self.history_nav.is_none()
            && !self.busy
        {
            self.editlast_armed = false;
            if exit_armed.is_some_and(|t| t.elapsed() < EXIT_WINDOW) {
                self.quit = true;
            } else {
                self.exit_armed = Some(std::time::Instant::now());
            }
            return;
        }
        if self.keys.matches(Action::Interrupt, k) || self.keys.matches(Action::ClearInput, k) {
            self.editlast_armed = false; // esc backs out of the armed confirm too
            self.todo_clear_armed = 0; // …and the same for /todo clear
            if self.history_nav.is_some() {
                // esc while browsing history: back to the draft, not wiping it
                self.exit_history_nav();
                return;
            }
            self.clear_input();
            return;
        }
        // alt+↑/alt+↓ hop between user prompts — checked before history nav,
        // which matches plain ↑/↓ without looking at modifiers
        if self.keys.matches(Action::PromptPrev, k) {
            self.jump_prompt(false);
            return;
        }
        if self.keys.matches(Action::PromptNext, k) {
            self.jump_prompt(true);
            return;
        }
        // up/down in the input box walk the sent-prompt history (the unsent draft
        // stashed aside); inside a multi-line entry they move the cursor by lines
        // first. Falls through to chat scroll when there is nothing to recall.
        if !self.vim || self.edit_mode == EditMode::Insert {
            if k.code == KeyCode::Up && self.history_up() {
                return;
            }
            if k.code == KeyCode::Down && self.history_down() {
                return;
            }
        }
        if self.keys.matches(Action::ScrollUp, k) {
            self.scroll_back += 1;
            return;
        }
        if self.keys.matches(Action::ScrollDown, k) {
            self.scroll_chat_down(1);
            return;
        }
        if self.keys.matches(Action::PageUp, k) {
            self.scroll_back += 20;
            return;
        }
        if self.keys.matches(Action::PageDown, k) {
            self.scroll_chat_down(20);
            return;
        }
        // Alt+Enter while a turn runs supplements it — this must run BEFORE the
        // rebindable Newline action, whose default binding IS alt+enter, or the
        // generic newline eats the key and the supplement branch is unreachable
        if self.busy
            && !self.input.is_empty()
            && k.code == KeyCode::Enter
            && k.modifiers.contains(KeyModifiers::ALT)
        {
            let (text, images) = self.take_submission();
            let choice = self.choice_for_reply(&text);
            self.clear_input();
            self.steer_prompt(
                serve,
                QueuedPrompt {
                    text,
                    images,
                    label: None,
                    choice,
                    todo: None,
                },
            );
            return;
        }
        if self.keys.matches(Action::Newline, k) {
            self.insert_char('\n');
            self.refresh_popup();
            return;
        }
        if self.vim && self.edit_mode == EditMode::Normal && self.normal_edit(k.code) {
            return;
        }
        match k.code {
            KeyCode::Enter
                if self.rendered_input().text.trim_start().starts_with('/')
                    && file_prompt(&self.input.iter().collect::<String>()).is_none() =>
            {
                // judge by the displayed text: an image chip's raw path also starts
                // with '/', but it is an attachment, not a slash command
                let text: String = self.input.iter().collect();
                let draft = self.take_history_draft();
                self.clear_input();
                self.run_slash(&text, serve); // commands stay live during a turn
                self.restore_draft(draft);
            }
            KeyCode::Enter if self.vim && self.edit_mode == EditMode::Insert => {
                self.insert_char('\n');
                self.refresh_popup();
            }
            KeyCode::Enter if self.vim => {}
            KeyCode::Enter if self.multiline_enter => {
                self.insert_char('\n');
                self.refresh_popup();
            }
            KeyCode::Enter if !self.busy => {
                // on a collapsed paste chip Enter expands it (like double-click), not sends
                if let Some(pi) = self.cursor_paste() {
                    self.pastes[pi].expanded = true;
                    self.input_sel = None;
                } else {
                    self.send_prompt(serve);
                }
            }
            KeyCode::Enter if !self.input.is_empty() && self.queue_auto_append => {
                // /queue auto append: ride the running turn instead of queueing
                let (text, images) = self.take_submission();
                let choice = self.choice_for_reply(&text);
                self.clear_input();
                self.steer_prompt(
                    serve,
                    QueuedPrompt {
                        text,
                        images,
                        label: None,
                        choice,
                        todo: None,
                    },
                );
            }
            KeyCode::Enter if !self.input.is_empty() => {
                // actually queue it: sent in order when the running turn finishes;
                // ctrl+c interrupts the turn AND drops the queue
                let (text, images) = self.take_submission();
                let choice = self.choice_for_reply(&text);
                let draft = self.take_history_draft();
                self.clear_input();
                self.enqueue_prompt_with_choice(text, images, None, choice);
                self.restore_draft(draft);
            }
            KeyCode::Enter => {}
            KeyCode::Char(c) if !ctrl && (!self.vim || self.edit_mode == EditMode::Insert) => {
                self.insert_char(c);
                // models.json can change under a running tango: reread it when /model is typed
                self.request_models_if_typing(serve);
                // other sessions start while this one runs: refetch the /send /resume
                // candidates as the argument begins (the popup fills in on the reply)
                if c == ' ' {
                    let t: String = self.input.iter().collect();
                    if (t == "/send " || t == "/resume ")
                        && !self
                            .pending
                            .iter()
                            .any(|(_, k)| matches!(k, Pending::ArgSessions))
                    {
                        let id = serve.command("sessions", vec![]);
                        self.pending.push((id, Pending::ArgSessions));
                    }
                }
                self.refresh_popup();
            }
            KeyCode::Backspace => {
                self.backspace_input();
                self.refresh_popup();
                self.request_models_if_typing(serve);
            }
            KeyCode::Delete => {
                self.delete_input();
                self.refresh_popup();
                self.request_models_if_typing(serve);
            }
            KeyCode::Left => self.move_input_cursor(true),
            KeyCode::Right => self.move_input_cursor(false),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.input.len(),
            // the argument menu of the command being typed, when it is not open
            KeyCode::Tab if self.picker.is_none() && self.viewer.is_none() => {
                let t = self.input.iter().collect::<String>();
                let tt = t.trim();
                let share_head = tt == "/share" || tt == "/handoff";
                let share_flags = (tt.starts_with("/share ") || tt.starts_with("/handoff "))
                    && tt
                        .split_whitespace()
                        .skip(1)
                        .all(|w| w == "--full" || w == "--run");
                if tt == "/cd" {
                    self.run_slash("/cd", serve);
                } else if share_head || share_flags {
                    self.run_slash(&t, serve);
                } else {
                    self.open_arg_popup();
                }
            }
            _ => {}
        }
    }
    // ---------- slash commands ----------

    pub(super) fn set_vim(&mut self, enabled: bool) {
        let was_vim = self.vim;
        self.vim = enabled;
        self.vim_command = None;
        self.edit_mode = EditMode::Insert;
        self.popup = None;
        if enabled {
            self.push(
                t("Vim 已开启 · INSERT 输入 · Esc 转 NORMAL · Alt+S 发送 · Enter 换行", "Vim is on · INSERT to type · Esc for NORMAL · Alt+S sends · Enter for a newline"),
                Tone::Success,
            );
        } else if was_vim {
            self.push(
                t("Vim 已关闭 · Enter 发送", "Vim is off · Enter sends"),
                Tone::Muted,
            );
        }
    }
}
