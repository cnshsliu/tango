use super::*;

impl App {
    /// One "[interrupt requested]" line while the interrupt is pending: holding Ctrl+C or
    /// hammering Esc resends the command each press, and the first line already says it.
    /// The "N prompts stay queued" notice before "[interrupt requested]"; repeating an
    /// interrupt does not repeat the notice when the queue has not changed.
    pub(super) fn note_queue_kept(&mut self) {
        if self.local_queue.is_empty() {
            return;
        }
        let line = tr!(
            "排队保留 {} 条（中断后自动继续）· /queue clear 全清"
                | "{} prompts stay queued (they continue after an interrupt) · /queue clear empties the queue",
            self.local_queue.len()
        );
        let said = self.lines.last().is_some_and(|l| l.text == line);
        if !said {
            self.push(line, Tone::Muted);
        }
    }
    pub(super) fn note_interrupt_requested(&mut self) {
        let line = t("[已请求中断]", "[interrupt requested]");
        // with a queued prompt the "N prompts stay queued" notice sits just above it
        let said = self.lines.iter().rev().take(2).any(|l| l.text == line);
        if !said {
            self.push(line, Tone::Warning);
        }
    }
    /// merge the WHOLE queue into the running turn (clickable [全部并入当前])
    pub(super) fn queue_action(&mut self, serve: &mut Serve, action: QueueAction) {
        match action {
            // Header click focuses the keyboard manager inside the box; the standing block
            // above remains the always-visible list.
            QueueAction::Header => {
                self.queue_manage = true;
                self.queue_sel = 0;
                self.close_other_managers(Manager::Queue);
                return;
            }
            // [并入] is the queue line's Steer: into the running turn if there still is
            // one, out as a prompt of its own if the turn ended while the prompt waited
            QueueAction::Supplement(i) => self.steer_queued(serve, i),
            QueueAction::Remove(i) => {
                if let Some(q) = self.local_queue.get(i).cloned() {
                    self.local_queue.remove(i);
                    let head: String = q
                        .text
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(40)
                        .collect();
                    self.push(
                        tr!(
                            "已移除排队 #{}：{head}" | "Removed queued #{}: {head}",
                            i + 1
                        ),
                        Tone::Muted,
                    );
                }
            }
            QueueAction::Edit(i) => self.edit_queued(i),
            QueueAction::SupplementAll => self.queue_supplement_all(serve),
            QueueAction::ClearAll => {
                let n = self.local_queue.len();
                self.local_queue.clear();
                self.push(
                    tr!("已清空 {n} 条排队提示" | "Cleared {n} queued prompts"),
                    Tone::Muted,
                );
            }
        }
        self.queue_sel = self.queue_sel.min(self.local_queue.len().saturating_sub(1));
        // nothing left to manage: the manager closes itself (merge all, or the last one
        // merged/removed) and the count line above the input goes with the queue
        if self.local_queue.is_empty() {
            self.queue_manage = false;
            self.queue_buttons.clear();
        // the queue still holds items: the expanded list stays up (a fresh queueing shows
        // it again on arrival), so the user keeps seeing what is left waiting
        } else if !self.input.is_empty() {
            self.queue_manage = false;
            self.queue_buttons.clear();
        } else {
            self.open_queue_on_arrival();
        }
    }

    /// /queue manager keys: ↑↓/j k pick a row, enter/m merges it, e edits it, d/delete
    /// drops it, a merges all, c clears, 1-9 jump to a row, esc/q close. Returns false for
    /// `/` so a typed command still reaches the input box (the manager steps aside).
    pub(super) fn queue_key(&mut self, serve: &mut Serve, k: crossterm::event::KeyEvent) -> bool {
        let n = self.local_queue.len();
        let sel = self.queue_sel.min(n.saturating_sub(1));
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.queue_manage = false;
                self.queue_buttons.clear();
            }
            KeyCode::Up | KeyCode::Char('k') => self.queue_sel = sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.queue_sel = (sel + 1).min(n.saturating_sub(1))
            }
            KeyCode::Char(c @ '1'..='9') => {
                let i = c as usize - '1' as usize;
                if i < n {
                    self.queue_sel = i;
                }
            }
            KeyCode::Enter | KeyCode::Char('m') if n > 0 => {
                self.queue_action(serve, QueueAction::Supplement(sel))
            }
            KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace if n > 0 => {
                self.queue_action(serve, QueueAction::Remove(sel))
            }
            KeyCode::Char('e') if n > 0 => self.queue_action(serve, QueueAction::Edit(sel)),
            KeyCode::Char('a') if n > 0 => self.queue_action(serve, QueueAction::SupplementAll),
            KeyCode::Char('c') if n > 0 => self.queue_action(serve, QueueAction::ClearAll),
            KeyCode::Char('/') => {
                self.queue_manage = false;
                self.queue_buttons.clear();
                return false;
            }
            _ => {}
        }
        true
    }

    pub(super) fn queue_supplement_all(&mut self, serve: &mut Serve) {
        if !self.busy {
            self.push(
                t(
                    "当前没有进行中的回合 — 排队会在回合结束后依次发送",
                    "No turn is running — the queue is sent in order after the turn ends",
                ),
                Tone::Muted,
            );
            return;
        }
        let n = self.local_queue.len();
        if n == 0 {
            return;
        }
        // one steer carrying them all, in order: one next message, not n stops
        let all = std::mem::take(&mut self.local_queue);
        let text = all
            .iter()
            .map(|q| q.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let images = all.iter().flat_map(|q| q.images.clone()).collect();
        let id = serve.command("steer", prompt_extras(text, images));
        self.pending.push((id, Pending::Steer));
        self.steering.insert(id, all);
    }

    /// grok's Steer on a queued prompt: the running turn takes the words at its next step
    /// instead of waiting for the turn to end; with no turn running they go out now, as Enter
    /// would have sent them (steering wakes the session either way).
    pub(super) fn steer_queued(&mut self, serve: &mut Serve, idx: usize) {
        if self.busy {
            if let Some(q) = self.local_queue.get(idx).cloned() {
                self.local_queue.remove(idx);
                self.queue_sel = self.queue_sel.min(self.local_queue.len().saturating_sub(1));
                self.steer_prompt(serve, q);
            }
            return;
        }
        if let Some(q) = self.local_queue.get(idx).cloned() {
            self.local_queue.remove(idx);
            self.queue_sel = self.queue_sel.min(self.local_queue.len().saturating_sub(1));
            self.submit_text(serve, q.text, q.images);
        }
    }

    /// Steer a prompt into the running turn: serve stops the model call and continues with
    /// these words as the next user message. Every such path goes through here (the manager's
    /// [并入], /queue auto append, Alt+Enter), so none can miss a turn that is
    /// already writing its final answer. When serve finds no prompt to steer, the words go out
    /// (or queue) as their own prompt.
    pub(super) fn steer_prompt(&mut self, serve: &mut Serve, q: QueuedPrompt) {
        let id = serve.command("steer", prompt_extras(q.text.clone(), q.images.clone()));
        self.pending.push((id, Pending::Steer));
        self.steering.insert(id, vec![q]);
    }

    /// Edit a queued prompt: it leaves the queue and its text and images are back in the
    /// input box to be changed and sent. A half-written draft goes onto the stash stack first,
    /// so repeated edits never overwrite an earlier parked draft.
    pub(super) fn edit_queued(&mut self, idx: usize) {
        let Some(q) = self.local_queue.get(idx).cloned() else {
            return;
        };
        if self.push_current_draft() {
            self.push(
                t(
                    "草稿已压入暂存栈 · ctrl+s 恢复最近一条",
                    "Draft pushed · ctrl+s pops the latest",
                ),
                Tone::Muted,
            );
        }
        self.local_queue.remove(idx);
        self.clear_input();
        // the queued text carries an [Image #N] marker per image (the chip's own text):
        // each marker becomes its path again, in order, and the path becomes its chip
        let mut text: String = q.text.clone();
        for (n, path) in q.images.iter().enumerate() {
            let markers = [format!("[图片 #{}]", n + 1), format!("[Image #{}]", n + 1)];
            for m in markers {
                if let Some(i) = text.find(&m) {
                    text.replace_range(i..i + m.len(), path);
                    break;
                }
            }
        }
        self.input = text.chars().collect();
        self.cursor = self.input.len();
        for path in &q.images {
            let chars: Vec<char> = path.chars().collect();
            let mut from = 0;
            while let Some(at) = (from..self.input.len().saturating_sub(chars.len()) + 1)
                .find(|&i| self.input[i..i + chars.len()] == chars[..])
            {
                // the first occurrence that is not a chip yet (a path may repeat)
                if self.pastes.iter().any(|p| p.start == at) {
                    from = at + 1;
                    continue;
                }
                self.insert_image_paste_at(path.clone(), at);
                break;
            }
        }
        self.cursor = self.input.len();
        self.queue_sel = self.queue_sel.min(self.local_queue.len().saturating_sub(1));
        let head: String = q
            .text
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(40)
            .collect();
        self.push(
            tr!(
                "✎ 排队 #{} 已取回输入框：{head} · 改完再发送"
                    | "✎ Queued #{} is back in the input box: {head} · edit, then send",
                idx + 1
            ),
            Tone::Muted,
        );
    }

    /// Draw the always-expanded queue block above the input. Rows are clickable: the header
    /// opens keyboard selection, each item has [改][并入][删], and the bulk row has
    /// [全部并入][清空]. A separator line sits between the queue and the input rule.
    pub(super) fn draw_queue_block(
        &mut self,
        f: &mut Frame,
        queue_a: Rect,
        area_w: u16,
        manage_h: u16,
    ) {
        self.queue_buttons.clear();
        if self.local_queue.is_empty() || queue_a.height == 0 {
            return;
        }
        let n = self.local_queue.len();
        let inner_x = INPUT_X;
        let inner_w = queue_a.width.saturating_sub(INPUT_X + 2).max(2);
        let inner_y = queue_a.y + 1;
        let rows_cap = queue_a.height.saturating_sub(3) as usize;

        // header row: title on the left, count and where it acts on the right
        let header = tr!(
            "⏳ 已排队 {n} · 回合结束依次发出 · 点这里或 /queue 管理"
                | "⏳ Queued {n} · sent in order when the turn ends · click here or /queue to manage"
        );
        f.render_widget(
            Paragraph::new(header).style(self.theme.style(Tone::Muted)),
            Rect {
                x: inner_x,
                y: queue_a.y,
                width: inner_w.saturating_sub(2).max(2),
                height: 1,
            },
        );
        // clicking the header focuses the keyboard manager inside the box (legacy actions)
        let head_rect = Rect {
            x: inner_x,
            y: queue_a.y,
            width: inner_w,
            height: 1,
        };
        self.queue_buttons.push((head_rect, QueueAction::Header));

        let btn_style = self.theme.style(Tone::Button);
        let del_style = self.theme.style(Tone::Warning);
        let row_w = inner_w as usize;
        let highlight = if self.queue_manage { self.queue_sel } else { usize::MAX };
        for (i, q) in self.local_queue.iter().enumerate().take(rows_cap) {
            let y = inner_y + i as u16;
            let shown = q
                .label
                .clone()
                .unwrap_or_else(|| q.text.lines().next().unwrap_or("").to_string());
            let head: String = shown.chars().take(row_w.saturating_sub(22)).collect();
            let (marker, style) = if i == highlight {
                ("❯", self.theme.style(Tone::Badge))
            } else {
                (" ", Style::default())
            };
            f.render_widget(
                Paragraph::new(format!("{marker}{}. {head}", i + 1)).style(style),
                Rect {
                    x: inner_x,
                    y,
                    width: inner_w.saturating_sub(21),
                    height: 1,
                },
            );
            let b0 = Rect {
                x: inner_x + inner_w.saturating_sub(20),
                y,
                width: 6,
                height: 1,
            };
            let b1 = Rect {
                x: inner_x + inner_w.saturating_sub(14),
                y,
                width: 7,
                height: 1,
            };
            let b2 = Rect {
                x: inner_x + inner_w.saturating_sub(7),
                y,
                width: 7,
                height: 1,
            };
            f.render_widget(Paragraph::new(t("[改]", "[Edit]")).style(btn_style), b0);
            f.render_widget(Paragraph::new(t("[并入]", "[Add]")).style(btn_style), b1);
            f.render_widget(Paragraph::new(t("[删]", "[Del]")).style(del_style), b2);
            self.queue_buttons.push((b0, QueueAction::Edit(i)));
            self.queue_buttons.push((b1, QueueAction::Supplement(i)));
            self.queue_buttons.push((b2, QueueAction::Remove(i)));
        }

        // bulk row at the bottom of the queue block
        let fy = queue_a.y + queue_a.height.saturating_sub(2);
        let fb1 = Rect {
            x: inner_x,
            y: fy,
            width: 11,
            height: 1,
        };
        let fb2 = Rect {
            x: inner_x + 12,
            y: fy,
            width: 8,
            height: 1,
        };
        f.render_widget(
            Paragraph::new(t("[全部并入]", "[Add all]")).style(btn_style),
            fb1,
        );
        f.render_widget(Paragraph::new(t("[清空]", "[Clear]")).style(del_style), fb2);
        self.queue_buttons
            .push((fb1, QueueAction::SupplementAll));
        self.queue_buttons.push((fb2, QueueAction::ClearAll));

        // separate line between the queue block and the input's own rule
        let sep_y = queue_a.y + queue_a.height.saturating_sub(1);
        let sep_style = self.theme.style(Tone::Muted);
        let sep: String = (0..area_w).map(|_| "─").collect();
        f.render_widget(
            Paragraph::new(sep).style(sep_style),
            Rect {
                x: 0,
                y: sep_y,
                width: area_w,
                height: 1,
            },
        );
        let _ = manage_h;
    }

    /// The standing queue line above the input: how many are waiting, and where to
    /// manage them. Information only — a click opens the manager inside the box, but
    /// nothing up here acts on a prompt by itself.
    pub(super) fn queue_panel_height(&self, term_h: u16) -> u16 {
        if self.local_queue.is_empty() {
            return 0;
        }
        ((self.local_queue.len() as u16) + 3)
            .min(term_h / 3)
            .max(3)
    }

    /// The queue block above the input is always expanded with its own header, rows and
    /// separator; the keyboard manager inside the box (legacy /queue mode) draws no frame
    /// of its own, so the box's rule stays the input rule.
    pub(super) fn queue_manage_height(&self, _term_h: u16) -> u16 {
        0
    }

    /// Only one manager fits the box's rule: `/todo`, `/queue` and `/problems` are mutually
    /// exclusive, whichever is open owns the title, the keys and the rows.
    pub(super) fn manage_height(&self, term_h: u16) -> u16 {
        if self.background_manage {
            self.background_manage_height(term_h)
        } else if self.todo_manage {
            self.todo_manage_height(term_h)
        } else if self.queue_manage {
            self.queue_manage_height(term_h)
        } else {
            self.problems_manage_height(term_h)
        }
    }

    /// Opening a manager sets the other two aside (their buttons and rows are rebuilt on the
    /// next draw, so nothing is left pointing at a rect that is no longer drawn).
    pub(super) fn close_other_managers(&mut self, keep: Manager) {
        if keep != Manager::Todo {
            self.todo_manage = false;
            self.todo_buttons.clear();
        }
        if keep != Manager::Queue {
            self.queue_manage = false;
            self.queue_buttons.clear();
        }
        if keep != Manager::Problems {
            self.problems_manage = false;
            self.problems_rows.clear();
            self.problems_fill_buttons.clear();
        }
        if keep != Manager::Background {
            self.background_manage = false;
            self.background_buttons.clear();
            self.background_rows.clear();
        }
    }

    /// The manager's own name on the rule, where the work text (`空闲`) otherwise sits.
    pub(super) fn manage_title(&self) -> String {
        if self.background_manage {
            self.background_manage_title()
        } else if self.queue_manage {
            tr!("已排队 ({})" | "Queued ({})", self.local_queue.len())
        } else if self.problems_manage {
            tr!("诊断 ({})" | "Problems ({})", self.problem_count())
        } else {
            tr!("待办管理 ({})" | "To-dos ({})", self.todos.len())
        }
    }

    pub(super) fn manage_keys(&self) -> String {
        if self.background_manage {
            return self.background_manage_keys();
        }
        if self.problems_manage {
            return t(
                "↑↓ 选 · enter 填入 · y 复制 · x 清空 · esc 退出",
                "↑↓ pick · enter fill · y copy · x clear · esc close",
            )
            .to_string();
        }
        if self.queue_manage {
            t(
                "↑↓ 选 · enter 并入 · e 改 · d 删 · a 全并 · c 清空 · esc 退出",
                "↑↓ pick · enter add · e edit · d delete · a add all · c clear · esc close",
            )
            .to_string()
        } else {
            self.todo_manage_keys()
        }
    }
}
