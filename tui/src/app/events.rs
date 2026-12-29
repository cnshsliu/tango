use super::*;

impl App {
    // ---------- event handling ----------

    /// Handle one event; returns true when the loop should end.
    pub fn handle(&mut self, ev: Event, serve: &mut Serve) -> bool {
        match ev {
            Event::Gone(_) => {
                if !self.quit {
                    self.err = Some(self.fatal_exit.clone().unwrap_or_else(|| {
                        t("tango serve 已退出", "tango serve exited").to_string()
                    }));
                }
                return true;
            }
            Event::Stderr(l) => self.push(format!("! {l}"), Tone::Muted),
            // 1s heartbeat: idle reconciliation is retried after drafts, dialogs or busy turns clear
            Event::Tick => {
                self.poll_restart_request();
                self.maybe_reconcile_background(serve);
            }
            Event::Resized(_, _) => self.last_visual_total = 0,
            Event::Paste(s) => {
                if let Some(sp) = self.secret.as_mut() {
                    // a pasted key: keep it out of the draft input; flatten stray newlines
                    let clean: String = s.chars().filter(|c| !c.is_control()).collect();
                    sp.value.push_str(clean.trim());
                } else if self.permission.is_none()
                    && self.picker.is_none()
                    && self.viewer.is_none()
                    && (!self.vim || self.edit_mode == EditMode::Insert)
                {
                    self.insert_paste(&s);
                    self.refresh_popup();
                }
            }
            Event::Mouse(m) => {
                // a dialog's hint key ("y 允许", "esc 关闭" …) is a button: the click is that
                // key press, routed exactly as typing it (the topmost dialog is drawn last)
                if let MouseEventKind::Down(MouseButton::Left) = m.kind {
                    let pos = Position::new(m.column, m.row);
                    if let Some((_, key)) = self
                        .hint_buttons
                        .iter()
                        .rev()
                        .find(|(r, _)| r.contains(pos))
                        .copied()
                    {
                        self.key(key, serve);
                        return false;
                    }
                }
                // the full-access dialog's checkbox row and 启用 button
                if self.full_access.is_some()
                    && let MouseEventKind::Down(MouseButton::Left) = m.kind
                {
                    let pos = Position::new(m.column, m.row);
                    if let Some((_, action)) = self
                        .full_access_buttons
                        .iter()
                        .find(|(r, _)| r.contains(pos))
                        .copied()
                    {
                        match action {
                            FullAccessAction::Toggle => {
                                self.full_access = self.full_access.map(|v| !v)
                            }
                            FullAccessAction::Enable => self.key(KeyCode::Enter.into(), serve),
                        }
                        return false;
                    }
                }
                // the always-expanded queue block above the input: row buttons, header focus,
                // and item-row selection are handled here even while the box holds a draft
                if let MouseEventKind::Down(MouseButton::Left) = m.kind
                    && !self.local_queue.is_empty()
                    && self.queue_area.contains(Position::new(m.column, m.row))
                {
                    let pos = Position::new(m.column, m.row);
                    if let Some((_, action)) = self
                        .queue_buttons
                        .iter()
                        .find(|(rect, _)| rect.contains(pos))
                        .cloned()
                    {
                        self.queue_action(serve, action);
                        return false;
                    }
                    // a click on an item row picks it for the keyboard actions
                    let inner_y = self.queue_area.y + 1;
                    if pos.y >= inner_y && (pos.y - inner_y) < self.local_queue.len() as u16 {
                        self.queue_sel = (pos.y - inner_y) as usize;
                        self.queue_manage = true;
                        self.close_other_managers(Manager::Queue);
                        return false;
                    }
                    return false;
                }
                // clicking the pinned running-backgrounds strip opens the Background Center
                if let MouseEventKind::Down(MouseButton::Left) = m.kind
                    && self.background_running_area.height > 0
                    && self.background_running_area.contains(Position::new(m.column, m.row))
                    && self.permission.is_none()
                    && self.secret.is_none()
                    && self.picker.is_none()
                    && self.viewer.is_none()
                    && self.full_access.is_none()
                {
                    self.run_slash("/tasks", serve);
                    return false;
                }
                // the prompt menu: hover lights the row under the mouse (pointer follows)
                if self.prompt_menu.is_some()
                    && let MouseEventKind::Moved = m.kind
                {
                    let pos = Position::new(m.column, m.row);
                    if let Some(i) = self
                        .prompt_menu_buttons
                        .iter()
                        .position(|(rect, _)| rect.contains(pos))
                    {
                        self.prompt_menu_sel = i;
                    }
                }
                // the prompt menu's clickable rows
                if self.prompt_menu.is_some()
                    && let MouseEventKind::Down(MouseButton::Left) = m.kind
                {
                    let pos = Position::new(m.column, m.row);
                    if let Some((_, n)) = self
                        .prompt_menu_buttons
                        .iter()
                        .find(|(rect, _)| rect.contains(pos))
                        .cloned()
                    {
                        match n {
                            1 => self.prompt_menu_copy(serve),
                            2 => self.prompt_menu_edit(serve),
                            3 => self.prompt_menu_resend(serve),
                            4 => self.prompt_menu_quote(),
                            5 => self.prompt_menu_cut_context(serve),
                            _ => self.prompt_menu_rewind(serve),
                        }
                        return false;
                    }
                    if !self.prompt_menu_area.contains(pos) {
                        self.prompt_menu = None;
                        self.prompt_menu_buttons.clear();
                    }
                    return false;
                }
                // the /todo dialog's clickable buttons
                if self.todo_manage
                    && let MouseEventKind::Down(MouseButton::Left) = m.kind
                {
                    let pos = Position::new(m.column, m.row);
                    if let Some((_, action)) = self
                        .todo_buttons
                        .iter()
                        .find(|(rect, _)| rect.contains(pos))
                        .cloned()
                    {
                        self.todo_action(serve, action);
                        return false;
                    }
                    self.todo_manage = false;
                    self.todo_buttons.clear();
                    return false;
                }
                // the Background Center's clickable buttons and rows
                if self.background_manage
                    && self.viewer.is_none()
                    && let MouseEventKind::Down(MouseButton::Left) = m.kind
                {
                    let pos = Position::new(m.column, m.row);
                    if let Some((_, action)) = self
                        .background_buttons
                        .iter()
                        .find(|(rect, _)| rect.contains(pos))
                        .cloned()
                    {
                        self.background_action(serve, action);
                        return false;
                    }
                    if let Some((_, i)) = self
                        .background_rows
                        .iter()
                        .find(|(rect, _)| rect.contains(pos))
                        .copied()
                    {
                        self.background_sel = i;
                        return false;
                    }
                    if !self.manage_area.contains(pos) {
                        self.close_background_center();
                    }
                    return false;
                }
                // hover lights the option under the mouse — the ❯ pointer and highlight
                // follow, like the pickers. A suggestion panel is the exception: it arms
                // itself at the end of a turn, so the mouse merely crossing it must not
                // move the pointer (Enter would then settle on whatever was hovered);
                // clicks and ↑↓ / numbers still work there. The own-answer line is not a
                // choice row, so typing an answer there is untouched; number+Enter still
                // picks (it has a free-text line, so digits are never instant hotkeys).
                if self.choices.is_some()
                    && !self.choices_collapsed
                    && !self
                        .choices
                        .as_ref()
                        .is_some_and(|c| c.suggest.is_some())
                    && let MouseEventKind::Moved = m.kind
                {
                    let pos = Position::new(m.column, m.row);
                    if let Some((_, idx)) = self
                        .choice_rows
                        .iter()
                        .find(|(rect, _)| rect.contains(pos))
                        .cloned()
                    {
                        if let Some(c) = self.choices.as_mut() {
                            c.sel = idx;
                        }
                    }
                }
                // a click on a choices-panel row picks that option
                if !self.choice_rows.is_empty()
                    && self.choices.is_some()
                    && !self.choices_collapsed
                    && let MouseEventKind::Down(MouseButton::Left) = m.kind
                {
                    let pos = Position::new(m.column, m.row);
                    if let Some((_, idx)) = self
                        .choice_rows
                        .iter()
                        .find(|(rect, _)| rect.contains(pos))
                        .cloned()
                    {
                        self.pick_choice(serve, idx);
                        return false;
                    }
                }
                if let Some(viewer) = self.viewer.as_mut() {
                    match m.kind {
                        MouseEventKind::ScrollUp => viewer.scroll_by(-3, viewer.max_scroll),
                        MouseEventKind::ScrollDown => viewer.scroll_by(3, viewer.max_scroll),
                        _ => {}
                    }
                } else if self.permission.is_some() {
                    // answers stay deliberate keyboard choices; the wheel only scrolls
                    match m.kind {
                        MouseEventKind::ScrollUp => {
                            if let Some(p) = self.permission.as_ref() {
                                let total =
                                    wrap_chat_rows(&[p.detail.clone()], self.perm_wrap_w).len();
                                let max_scroll = total.saturating_sub(PERM_PREVIEW_ROWS);
                                self.perm_scroll =
                                    self.perm_scroll.saturating_sub(1).min(max_scroll);
                            }
                        }
                        MouseEventKind::ScrollDown => {
                            if let Some(p) = self.permission.as_ref() {
                                let total =
                                    wrap_chat_rows(&[p.detail.clone()], self.perm_wrap_w).len();
                                let max_scroll = total.saturating_sub(PERM_PREVIEW_ROWS);
                                self.perm_scroll = (self.perm_scroll + 1).min(max_scroll);
                            }
                        }
                        _ => {}
                    }
                } else if self.picker.is_some() {
                    let pos = Position::new(m.column, m.row);
                    let kind = self.picker.as_ref().unwrap().kind;
                    // the info row's mode / model labels toggle their picker; the other
                    // label swaps to its own picker (only one is ever open)
                    if let MouseEventKind::Down(MouseButton::Left) = m.kind
                        && !self.picker_area.contains(pos)
                    {
                        // the quick replies are a dropdown: a click anywhere outside closes
                        // it and does nothing else
                        let on_label = self.mode_area.width > 0 && self.mode_area.contains(pos);
                        if on_label {
                            self.picker = None;
                            if kind != PickerKind::Mode {
                                self.open_mode_picker();
                            }
                            return false;
                        }
                        if self.model_area.width > 0 && self.model_area.contains(pos) {
                            self.picker = None;
                            if kind != PickerKind::Model {
                                self.run_slash("/model", serve);
                            }
                            return false;
                        }
                        if self.effort_area.width > 0 && self.effort_area.contains(pos) {
                            self.picker = None;
                            self.run_slash("/effort", serve);
                            return false;
                        }
                        // any other click outside closes it — the same dropdown rule as the
                        // quick replies and the prompt menu (the label shortcuts above still swap)
                        self.picker = None;
                        return false;
                    }
                    match m.kind {
                        // hover: the ▸ pointer and the highlight follow the mouse, so a click
                        // lands on exactly the row that is lit — tight one-line rows stay
                        // safe to click (↑↓ already move the same pointer)
                        MouseEventKind::Moved
                            if self.picker_area.contains(Position::new(m.column, m.row)) =>
                        {
                            let row = m.row.saturating_sub(self.picker_area.y + 1) as usize;
                            let index = {
                                let p = self.picker.as_ref().unwrap();
                                let query_rows = usize::from(p.filterable());
                                row.checked_sub(query_rows)
                                    .and_then(|r| self.picker_rows.get(r))
                                    .copied()
                                    .flatten()
                            };
                            if let Some(index) = index {
                                let p = self.picker.as_mut().unwrap();
                                if index < p.filtered_items().len() {
                                    p.sel = index;
                                }
                            }
                        }
                        MouseEventKind::ScrollUp => {
                            let p = self.picker.as_mut().unwrap();
                            p.sel = p.sel.saturating_sub(1);
                        }
                        MouseEventKind::ScrollDown => {
                            let p = self.picker.as_mut().unwrap();
                            let len = p.filtered_items().len();
                            p.sel = (p.sel + 1).min(len.saturating_sub(1));
                        }
                        MouseEventKind::Down(MouseButton::Left)
                            if self.picker_area.contains(Position::new(m.column, m.row)) =>
                        {
                            let row = m.row.saturating_sub(self.picker_area.y + 1) as usize;
                            let p = self.picker.as_ref().unwrap();
                            let query_rows = usize::from(p.filterable());
                            // map the clicked display row back to an item; header rows do nothing
                            let index = row
                                .checked_sub(query_rows)
                                .and_then(|r| self.picker_rows.get(r))
                                .copied()
                                .flatten();
                            if let Some(index) = index {
                                if index < p.filtered_items().len() {
                                    self.picker.as_mut().unwrap().sel = index;
                                    self.accept_picker(serve);
                                }
                            }
                        }
                        _ => {}
                    }
                } else if self.popup.is_some() {
                    match m.kind {
                        MouseEventKind::ScrollUp => {
                            let p = self.popup.as_mut().unwrap();
                            p.sel = p.sel.saturating_sub(1);
                        }
                        MouseEventKind::ScrollDown => {
                            let p = self.popup.as_mut().unwrap();
                            p.sel = (p.sel + 1).min(p.items.len().saturating_sub(1));
                        }
                        MouseEventKind::Down(MouseButton::Left)
                            if self.popup_area.contains(Position::new(m.column, m.row)) =>
                        {
                            // + the scroll offset the draw applied (selection kept in view)
                            let skip = self.popup.as_ref().unwrap().sel.saturating_sub(5);
                            let shown = m.row.saturating_sub(self.popup_area.y + 1) as usize;
                            let row = shown + skip;
                            // only the 6 drawn rows pick; the blank and hint rows below do not
                            if shown < 6 && row < self.popup.as_ref().unwrap().items.len() {
                                self.popup.as_mut().unwrap().sel = row;
                                // a command row runs on click, as it does on Enter
                                if self
                                    .popup
                                    .as_ref()
                                    .is_some_and(|p| p.kind == PopKind::Slash)
                                {
                                    self.run_popup_row(serve);
                                } else {
                                    self.accept_popup();
                                }
                            }
                        }
                        _ => {}
                    }
                } else if self.background_manage {
                    // the wheel scrolls the Background Center window, never the chat and
                    // never the selection (moving the mouse over rows changes nothing;
                    // only a click or ↑↓ picks a row)
                    let total = self.background_panel_rows().len();
                    let max_start = total.saturating_sub(self.background_page.max(1));
                    match m.kind {
                        MouseEventKind::ScrollUp => {
                            self.background_scroll =
                                self.background_scroll.min(max_start).saturating_sub(3);
                        }
                        MouseEventKind::ScrollDown => {
                            self.background_scroll =
                                (self.background_scroll + 3).min(max_start);
                        }
                        _ => {}
                    }
                } else if self.problems_manage {
                    // the wheel scrolls the /problems list, never the chat behind it
                    let n = self.problem_count();
                    match m.kind {
                        // hover lights the row under the mouse, like the pickers
                        MouseEventKind::Moved => {
                            let pos = Position::new(m.column, m.row);
                            if let Some(i) = self
                                .problems_rows
                                .iter()
                                .find(|(r, _)| r.contains(pos))
                                .map(|(_, i)| *i)
                            {
                                self.problems_sel = i;
                            }
                        }
                        MouseEventKind::ScrollUp => {
                            self.problems_sel = self.problems_sel.saturating_sub(3)
                        }
                        MouseEventKind::ScrollDown => {
                            self.problems_sel = (self.problems_sel + 3).min(n.saturating_sub(1))
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            // [填入] writes that diagnostic's fix request into the draft; a
                            // click on the row's text only picks it; outside closes the manager
                            let pos = Position::new(m.column, m.row);
                            if let Some((_, i)) = self
                                .problems_fill_buttons
                                .iter()
                                .find(|(r, _)| r.contains(pos))
                                .cloned()
                            {
                                self.problems_sel = i;
                                self.problems_key(crossterm::event::KeyEvent::new(
                                    KeyCode::Enter,
                                    KeyModifiers::NONE,
                                ));
                                return false;
                            }
                            if let Some(i) = self
                                .problems_rows
                                .iter()
                                .find(|(r, _)| r.contains(pos))
                                .map(|(_, i)| *i)
                            {
                                self.problems_sel = i;
                            } else if !self.manage_area.contains(pos) {
                                self.close_problems();
                            }
                        }
                        _ => {}
                    }
                } else {
                    match m.kind {
                        MouseEventKind::Moved => {
                            let pos = Position::new(m.column, m.row);
                            self.paste_hover = if self.input_area.contains(pos) {
                                let d = self.input_index_at(m.row, m.column);
                                self.text_paste_at_display(d)
                            } else {
                                None
                            };
                            self.todos_fold_hover =
                                self.chat_area.contains(pos) && self.todos_fold_area.contains(pos);
                        }
                        MouseEventKind::ScrollUp => {
                            // the wheel over an inline sub-agent log scrolls that log, not the chat
                            if let Some(key) = self.task_log_area_at(Position::new(m.column, m.row))
                            {
                                self.scroll_task_log(&key, true);
                                return false;
                            }
                            self.sel_send = None; // the text under it scrolled away
                            self.prompt_menu = None; // and so did the bubble its menu named
                            self.scroll_back += 3
                        }
                        MouseEventKind::ScrollDown => {
                            if let Some(key) = self.task_log_area_at(Position::new(m.column, m.row))
                            {
                                self.scroll_task_log(&key, false);
                                return false;
                            }
                            self.sel_send = None;
                            self.prompt_menu = None;
                            self.scroll_chat_down(3)
                        }
                        // one ordered click handler: input-box image chip → jump badge →
                        // chat press (selection anchor; chips/paths/viewers wait for
                        // release so a drag from anywhere can select text)
                        MouseEventKind::Down(MouseButton::Left) => {
                            let pos = Position::new(m.column, m.row);
                            // the selection's "发送到输入框" label: quote into the input box
                            if let Some((text, rect)) = self.sel_send.clone() {
                                if rect.contains(pos) {
                                    self.sel_send = None;
                                    self.send_selection_to_input(&text);
                                    return false;
                                }
                                self.sel_send = None; // any other press dismisses it
                            }
                            // clicking the history emoji at the left of the status bar opens /history
                            if self.history_area.width > 0 && self.history_area.contains(pos) {
                                self.run_slash("/history", serve);
                                return false;
                            }
                            // clicking the status-bar problems badge opens /problems
                            if self.problems_area.width > 0 && self.problems_area.contains(pos) {
                                self.run_slash("/problems", serve);
                                return false;
                            }
                            // clicking the status-bar sess span copies the full id
                            if self.session_id_area.width > 0 && self.session_id_area.contains(pos)
                            {
                                let id = self.session_full.clone();
                                match self.copy_to_clipboard(&id) {
                                    Ok(()) => self.toast(tr!(
                                        "已复制会话 id：{id}" | "Copied the session id: {id}"
                                    )),
                                    Err(e) => self.push(
                                        tr!("复制失败：{e}" | "Copy failed: {e}"),
                                        Tone::Error,
                                    ),
                                }
                                return false;
                            }
                            // clicking the model in the input info row opens the model
                            // picker, the current model preselected
                            if self.model_area.width > 0 && self.model_area.contains(pos) {
                                self.run_slash("/model", serve);
                                return false;
                            }
                            // …the footer's mode button opens the mode picker on the current
                            // mode; the Shift+Tab key itself cycles
                            if self.mode_area.width > 0 && self.mode_area.contains(pos) {
                                self.open_mode_picker();
                                return false;
                            }
                            // the footer's level button opens the effort picker
                            if self.effort_area.width > 0 && self.effort_area.contains(pos) {
                                self.run_slash("/effort", serve);
                                return false;
                            }
                            // the input rule's git labels (idle only): commit preloads
                            // `/commit <message>` for typing, push runs git push at once
                            if m.row == self.input_area.y && !self.rule_label_areas.is_empty() {
                                let hit =
                                    self.rule_label_areas.iter().find(|(_, r)| r.contains(pos));
                                if let Some((label, _)) = hit.copied() {
                                    match label {
                                        RuleLabel::Actions => {
                                            // commit / push / commit+push / acceptance / … in one list
                                            self.open_idle_actions_picker();
                                        }
                                        RuleLabel::Next => {
                                            // the high-frequency replies, "what's next?"
                                            // first — picking one sends it
                                            self.open_quick_picker();
                                        }
                                        RuleLabel::Background => {
                                            // the BG button opens the Background Center
                                            self.run_slash("/tasks", serve);
                                        }
                                    }
                                    return false;
                                }
                            }
                            // a double-click on an input-box image chip opens the image, like a
                            // chip in the chat; the first click is an ordinary press
                            self.input_sel = None;
                            if self.input_area.contains(pos) {
                                if let Some(path) = self.input_image_at(m.row, m.column) {
                                    let double = self.input_last_click.is_some_and(|(t, r, _)| {
                                        r == m.row && t.elapsed().as_millis() < 400
                                    });
                                    if double {
                                        self.input_last_click = None;
                                        self.input_dragging = false;
                                        self.open_image(&path);
                                        return false;
                                    }
                                }
                                // the rule row is decoration; text rows start a selection
                                if m.row > self.input_area.y {
                                    self.input_press(m.row, m.column);
                                    return false;
                                }
                            }
                            if let Some((area, back)) = self.prompt_header
                                && area.contains(pos)
                            {
                                self.scroll_back = back;
                            } else if self.jump_area.contains(pos) {
                                self.jump_to_bottom();
                            } else if self.todos_fold_area.contains(pos) {
                                self.todo_manage = true;
                                self.todo_sel = 0;
                            } else if self.chat_area.contains(pos) {
                                self.chat_press(m.row, m.column);
                            }
                        }
                        MouseEventKind::Drag(MouseButton::Left) if self.input_dragging => {
                            self.input_drag(m.row, m.column)
                        }
                        MouseEventKind::Drag(MouseButton::Left) => self.chat_drag(m.row, m.column),
                        MouseEventKind::Up(MouseButton::Left) if self.input_dragging => {
                            self.input_release()
                        }
                        MouseEventKind::Up(MouseButton::Left) => {
                            self.chat_release(self.chat_area.y, m.row, m.column)
                        }
                        _ => {}
                    }
                }
            }
            Event::Key(k) if k.kind == KeyEventKind::Release => {}
            Event::Key(k) => self.key(k, serve),
            Event::Server(_, f) => {
                // a (re)attached child: redraw the session's past turns before anything new
                if f.kind() == "hello" {
                    let id = serve.command("history", vec![]);
                    self.pending.push((id, Pending::History));
                    let id = serve.command("models", vec![]);
                    self.pending.push((id, Pending::ArgModels));
                    let id = serve.command("sessions", vec![]);
                    self.pending.push((id, Pending::ArgSessions));
                }
                self.dispatch(f, serve)
            }
        }
        false
    }
}
