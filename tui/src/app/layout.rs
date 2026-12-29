use super::*;

impl App {
    // ---------- rendering ----------

    /// Input box rows: the work rule, the text rows, the bottom border. No blank padding
    /// rows: the draft sits right under the rule, the border right under the draft.
    pub(super) fn input_height(&self, width: u16) -> u16 {
        // the choices panel shows the draft on its own-answer line, inside this box: the box
        // keeps its bottom border only then, so a long answer never grows it
        if self.own_answer_focused() {
            return 2;
        }
        let text = self
            .input_layout(Self::input_text_w(width))
            .lines
            .len()
            .min(8) as u16;
        text + 2
    }

    /// Width the draft wraps at: the left bar and its gap take INPUT_X columns, and the right
    /// border keeps one column for itself plus one of air before it, so the text never
    /// touches the frame.
    pub(super) fn input_text_w(width: u16) -> u16 {
        width.saturating_sub(INPUT_X + 2).max(1)
    }

    /// First screen row of the draft text (right under the rule).
    pub(super) fn input_text_top(&self) -> u16 {
        self.input_area.y + 1
    }

    /// Draft rows visible: the block minus the bottom border row.
    pub(super) fn input_visible(&self) -> usize {
        self.input_area.height.saturating_sub(2).max(1) as usize
    }

    pub(super) fn chat_height(&self, area: Rect, input_h: u16) -> usize {
        (area.height.saturating_sub(1 + input_h)) as usize
    }

    /// The open picker's title: on the input box's rule when the picker is inline.
    /// What the open picker needs on screen: `(window rows, query rows, pagination row,
    /// hint rows, total rows)`. The layout reserves the total; the draw uses the same
    /// window, so the picker never asks for more rows than it fills.
    pub(super) fn picker_metrics(&self, width: u16, term_h: u16) -> Option<(usize, usize, usize, usize, u16)> {
        let p = self.picker.as_ref()?;
        let filtered = p.filtered_items();
        let two_line =
            Picker::session_scoped(p.kind)
                || p.kind == PickerKind::Worktree
                || p.kind == PickerKind::Hygiene
                || p.kind == PickerKind::Storage;
        let per = if two_line { 2usize } else { 1 };
        let headers = filtered
            .iter()
            .filter(|it| !it.group.is_empty())
            .count()
            .min(filtered.len());
        let line_count = filtered.len() * per + headers;
        let query_rows = usize::from(p.filterable());
        let iw = width.saturating_sub(INPUT_X + 2).max(20);
        let hint_rows = crate::dialog::hint_block_rows(&self.picker_hint(), iw).min(2) as usize;
        if p.kind == PickerKind::Session {
            // the session manager is the tall one: 80% of the terminal height (the other
            // pickers stay compact — half the screen at most)
            let budget = ((term_h as usize) * 80 / 100).max(3);
            let base = query_rows + hint_rows;
            // reserve the "a–b / n" counter row only when the list really overflows
            let mut pagination = 1usize;
            let mut window = budget.saturating_sub(base + pagination) / per;
            if line_count <= window * per {
                pagination = 0;
                window = budget.saturating_sub(base) / per;
            }
            let window = window.max(1);
            let rows = (window * per).min(line_count);
            let total = (rows + pagination + base) as u16;
            return Some((
                window,
                query_rows,
                pagination,
                hint_rows,
                total.min(budget as u16).max(3),
            ));
        }
        let pagination = usize::from(line_count > 14);
        let window = if two_line { 14 / per } else { 14 };
        // the window counts display rows; a two-line item takes `per` terminal rows, so the
        // box must budget the expanded height (counting display rows here left it short and
        // the hint row overlapped the last item)
        let rows = (window * per).min(line_count);
        let total = (rows + pagination + query_rows + hint_rows) as u16;
        Some((
            window,
            query_rows,
            pagination,
            hint_rows,
            total.min(term_h / 2).max(3),
        ))
    }

    /// The picker's key hint, as rows inside the box (the rule only carries the short form).
    pub(super) fn picker_hint(&self) -> &'static str {
        let p = match self.picker.as_ref() {
            Some(p) => p,
            None => return "",
        };
        if p.kind == PickerKind::Session {
            t(
                "输入 过滤 · ↑↓ 选 · enter 打开 · space 预览 · ctrl+v 详情 · ctrl+l 闲置 · ctrl+f 状态 · ctrl+s 排序 · ctrl+x 回收站 · ctrl+e 永久删除 · ctrl+d 归档 · ctrl+k 置顶 · ctrl+t 标签 · ctrl+g 批量 · ctrl+z 撤销 · ctrl+a 全部项目 · ctrl+b 本分支 · ctrl+r 改名 · ctrl+y 复制 id · esc 取消",
                "Type to filter · ↑↓ pick · enter open · space preview · ctrl+v detail · ctrl+l idle · ctrl+f state · ctrl+s sort · ctrl+x trash · ctrl+e delete forever · ctrl+d archive · ctrl+k pin · ctrl+t tags · ctrl+g bulk · ctrl+z undo · ctrl+a all projects · ctrl+b this branch · ctrl+r rename · ctrl+y copy id · esc cancel",
            )
        } else if p.kind == PickerKind::Cwd {
            t(
                "输入 /路径 回车直接切换 · ↑↓ 选择用过的目录 · 末项自己输入 · esc 取消",
                "Type /path + Enter to switch straight to it · ↑↓ pick a directory you used · the last row types your own · esc cancel",
            )
        } else if p.kind == PickerKind::Model {
            t(
                "输入 过滤 · ↑↓/滚轮 选模型 · ←→ 推理力度（随回车一起生效）· enter 确认 · esc 取消",
                "Type to filter · ↑↓/wheel pick a model · ←→ reasoning effort (applied with Enter) · enter confirm · esc cancel",
            )
        } else if p.kind == PickerKind::Worktree {
            t(
                "enter 进入 · m 合并 · d 删除 · n 新建 · 输入 过滤 · ↑↓/滚轮 选择 · esc 关闭",
                "enter go there · m merge · d remove · n new · type to filter · ↑↓/wheel select · esc close",
            )
        } else if p.kind == PickerKind::Hygiene {
            t(
                "输入 过滤 · ↑↓/滚轮 选择 · enter 关闭/重开或动作 · 阈值行 ←→ 调天数 · esc 完成",
                "Type to filter · ↑↓/wheel pick · enter close/reopen or run an action · ←→ on the threshold row changes days · esc done",
            )
        } else if p.kind == PickerKind::Storage {
            t(
                "↑↓ 选 · enter 清理该行（清单即 dry-run，删了不可恢复）· esc 关闭",
                "↑↓ pick · enter cleans that row (this list is the dry run; deletion is permanent) · esc close",
            )
        } else if p.filterable() {
            t(
                "输入 过滤 · ↑↓/滚轮 选择 · enter 确认 · esc 取消",
                "Type to filter · ↑↓/wheel select · enter confirm · esc cancel",
            )
        } else {
            match p.kind {
                PickerKind::NvimBackend => t(
                    "↑↓/滚轮 选择 · enter 确认 · esc 使用内置查看器",
                    "↑↓/wheel select · enter confirm · esc use the built-in viewer",
                ),
                PickerKind::EditResolution => t(
                    "↑↓ 选择 · enter 提交 · esc 取消",
                    "↑↓ select · enter submit · esc cancel",
                ),
                PickerKind::Trust => t(
                    "↑↓ 选择 · enter 确认 · esc 稍后（本次不生效，/trust 再选）",
                    "↑↓ select · enter confirm · esc later (off for now; /trust asks again)",
                ),
                PickerKind::SnapshotPrune => t(
                    "↑↓ 选择 · enter 确认 · esc 稍后（/snapshot 再处理）",
                    "↑↓ select · enter confirm · esc later (/snapshot)",
                ),
                _ => t(
                    "↑↓ 选择 · enter 确认 · esc 取消",
                    "↑↓ select · enter confirm · esc cancel",
                ),
            }
        }
    }

    /// The keys shown on the input box rule while the picker is inline: the short form.
    pub(super) fn picker_rule_keys(&self) -> String {
        let p = match self.picker.as_ref() {
            Some(p) => p,
            None => return String::new(),
        };
        if p.kind == PickerKind::Hygiene {
            return t(
                "输入 过滤 · ↑↓ 选 · enter 关闭/重开 · 阈值行 ←→ · esc 完成",
                "type to filter · ↑↓ pick · enter close/reopen · ←→ threshold · esc done",
            )
            .to_string();
        }
        if p.kind == PickerKind::Storage {
            return t(
                "↑↓ 选 · enter 清理该行 · esc 关闭",
                "↑↓ pick · enter cleans that row · esc close",
            )
            .to_string();
        }
        if p.filterable() {
            t(
                "输入 过滤 · ↑↓ 选 · enter 确认 · esc 取消",
                "type to filter · ↑↓ pick · enter ok · esc cancel",
            )
            .to_string()
        } else {
            t(
                "↑↓ 选 · enter 确认 · esc 取消",
                "↑↓ pick · enter ok · esc cancel",
            )
            .to_string()
        }
    }

    pub(super) fn picker_title(&self) -> &'static str {
        let p = match self.picker.as_ref() {
            Some(p) => p,
            None => return "",
        };
        match p.kind {
            PickerKind::Model => t("选择模型", "Pick a model"),
            PickerKind::Mode => t(
                "执行授权 · 选中即切换",
                "Execution access · picking one switches to it",
            ),
            PickerKind::Session => t("选择会话", "Pick a session"),
            PickerKind::HandoffTarget => t(
                "分享给哪个会话 · 当前会话的摘要会并入它",
                "Share to which session · this session's brief is merged into it",
            ),
            PickerKind::TakeoverSource => t(
                "接管哪个会话 · 它的摘要会并入当前会话",
                "Take over which session · its brief is merged into this one",
            ),
            PickerKind::SendTarget => t(
                "把消息发给哪个会话 · 选好后再输入内容",
                "Send the message to which session · the text is typed after",
            ),
            PickerKind::Orch => t(
                "协作模式 · 选中后预填对应命令",
                "Collaboration mode · picking one prefills its command",
            ),
            PickerKind::IdleActions => t("动作 · 选中即执行", "Actions · picking one runs it"),
            PickerKind::Hygiene => t(
                "上下文卫生 · 技能/MCP 管理 · enter 关闭或重开",
                "Context hygiene · skills/MCP manager · enter closes or reopens",
            ),
            PickerKind::Storage => t(
                "存储清理 · 清单即 dry-run · enter 清理所选行（不可恢复）",
                "Storage cleanup · the list is the dry run · Enter cleans the highlighted row (permanent)",
            ),
            PickerKind::Timeline => t(
                "时间轴 · 选中即回滚到该回合之前",
                "Timeline · picking an entry rewinds to before that turn",
            ),
            PickerKind::Find => t(
                "搜索命中 · 本会话=回滚到该处 · 他会话=切换过去",
                "Search hits · this session = rewind to it · other session = switch to it",
            ),
            PickerKind::Preset => t(
                "提示模板 · 选中填入输入框（不发送）",
                "Prompt templates · picking one fills the input box (nothing is sent)",
            ),
            PickerKind::Permissions => t(
                "允许规则 · /permissions rm <rule> 移除",
                "Allow rules · /permissions rm <rule> removes one",
            ),
            PickerKind::Skills => t(
                "技能列表 · global=全局 project=项目",
                "Skills · global = your machine, project = this repo",
            ),
            PickerKind::Worktree => t(
                "worktree · 回车进入",
                "Worktrees · Enter moves the session into one",
            ),
            PickerKind::Trust => t(
                "信任此项目的配置？（详情见上方）",
                "Trust this project's config? (details above)",
            ),
            PickerKind::SnapshotPrune => t("清理这些过期快照？", "Prune these stale snapshots?"),
            PickerKind::Command => t("命令面板", "Command palette"),
            PickerKind::History => t("搜索 prompt 历史", "Search prompt history"),
            PickerKind::Theme => t("选择主题", "Pick a theme"),
            PickerKind::Language => t("选择界面语言", "Pick the interface language"),
            PickerKind::NvimBackend => {
                t("检测到 Neovim，如何查看？", "Neovim found — view with it?")
            }
            PickerKind::EditResolution => t(
                "内容已修改，如何处理？",
                "The content was modified — what now?",
            ),
            PickerKind::Cwd => t("选择工作目录", "Pick a working directory"),
        }
    }

    /// of its own — its rows sit inside the input box, between its side spines, starting
    /// where the draft's text starts — so the question and the options wrap at the box's
    /// inner width and long asks stay fully readable. `max_h` is what the screen can spare
    /// (everything else keeps its rows); a panel taller than that is clipped in `draw`.
    /// `framed` (a permission request holds the input box at the same time): the panel keeps
    /// its own border and its hint block below, as it did before it moved into the box.
    /// Height of the choices panel as a layout row: 0 when hidden. The panel has no frame
    pub(super) fn choices_panel_height(&self, width: u16, _term_h: u16, max_h: u16, framed: bool) -> u16 {
        let Some(c) = &self.choices else { return 0 };
        if self.choices_collapsed {
            return 0;
        }
        // at least 2: a wide character never fits a one-column row, and the wrapper would
        // never advance
        let iw = (width.saturating_sub(INPUT_X + 2)).max(2) as usize; // the input box's inner width
        // a stand-in ask (nothing was written before ?choice) only repeats the title
        let q_rows = if Self::is_stand_in_ask(&c.question, self.chat_language()) {
            0
        } else {
            wrap_chat_rows(&[c.question.clone()], iw).len() as u16
        };
        // option labels wrap at the dialog width: every row counted, nothing cut
        let head_w = 5 + usize::from(c.options.len() >= 10);
        let label_rows: u16 = c
            .options
            .iter()
            .map(|o| {
                wrap_chat_rows(&[o.label.clone()], iw.saturating_sub(head_w).max(1)).len() as u16
            })
            .sum();
        // notes and preview lines wrap like the labels: every row counted, nothing cut
        let notes: u16 = c
            .options
            .iter()
            .filter_map(|o| o.note.as_ref())
            .map(|n| wrap_chat_rows(&[n.clone()], iw.saturating_sub(6).max(1)).len() as u16)
            .sum();
        let preview: u16 = c
            .preview
            .iter()
            .map(|l| wrap_chat_rows(&[l.clone()], iw.saturating_sub(4).max(1)).len() as u16)
            .sum();
        // + the explain row and the own-answer line under it: the input box's draft hides
        // while the panel is open, so the panel is where the typing shows
        let explain = usize::from(c.suggest.is_none() && !c.predicted && !c.quick);
        let content = q_rows + preview + label_rows + notes + explain as u16 + 1;
        if framed {
            let iw = (Self::choice_panel_width(width) as usize).saturating_sub(2);
            let hint = crate::dialog::hint_block_rows(&self.choice_hint(), iw as u16);
            return (content + 2 + hint).min(max_h).max(3);
        }
        // the title and the keys ride on the box's rule, so no frame and no hint rows are
        // counted; every row shows as long as the screen can give it room (`max_h` already
        // leaves the chat its min rows and the input/footer/status their own) — text,
        // every option, the explain row and the answer line are never dropped for a
        // half-screen cap
        content.min(max_h)
    }

    /// Width of the framed choices panel / permission dialog: a fixed column at the left
    /// edge (never centered), as wide as the terminal allows.
    pub(super) fn choice_panel_width(width: u16) -> u16 {
        dialog_width(width).max(3)
    }

    /// Rows the /todo manager needs inside the input box: the entries, a section rule and
    /// the kept ideas under them. 0 when it is not open (the standing panel is separate).
    pub(super) fn todo_manage_height(&self, term_h: u16) -> u16 {
        if !self.todo_manage {
            return 0;
        }
        let rows = self.todos.len().min(12)
            + usize::from(!self.someday_items.is_empty())
            + self.someday_items.len().min(4);
        (rows as u16).min(term_h / 3).max(3)
    }

    /// The manager's rule: title where the work text sits, keys at the right end.
    pub(super) fn todo_manage_keys(&self) -> String {
        t(
            "↑↓ 选 · enter 去做 · x 完成 · d 删除 · esc 退出",
            "↑↓ pick · enter work · x done · d delete · esc close",
        )
        .to_string()
    }

    /// Rows the full-access acknowledgement needs inside the input box: intro, a blank,
    /// the three risks, a blank, the warning and the checkbox row. 0 when it is not up.
    pub(super) fn ack_panel_height(&self) -> u16 {
        u16::from(self.full_access.is_some()) * 9
    }

    pub(super) fn ack_title(&self) -> String {
        t("⚠ 要启用完全放行吗？", "⚠ Turn on full access?").to_string()
    }

    pub(super) fn ack_keys(&self) -> String {
        if self.full_access == Some(true) {
            t("enter 确认启用 · esc 取消", "enter confirm · esc cancel").to_string()
        } else {
            t("空格 勾选了解风险 · esc 取消", "space tick · esc cancel").to_string()
        }
    }

    /// The masked secret prompt inside the input box: title, keys, and the body rows
    /// (prompt line, `VAR ••••`, the no-echo note).
    pub(super) fn secret_view(&self, width: u16) -> Option<(String, String, Vec<Line<'static>>, usize)> {
        let s = self.secret.as_ref()?;
        let inner_w = width.saturating_sub(INPUT_X + 2).max(20) as usize;
        let mut body: Vec<Line> = Vec::new();
        let prompt = if s.prompt.is_empty() {
            t("输入变量的值（不回显）", "Type the value (not echoed)").to_string()
        } else {
            s.prompt.clone()
        };
        for r in wrap_chat_rows(&[prompt], inner_w) {
            body.push(Line::from(Span::styled(r.text, self.theme.style(Tone::Warning))));
        }
        let masked = "•".repeat(s.value.chars().count());
        let shown = if masked.is_empty() {
            t("（空）", "(empty)").to_string()
        } else {
            masked
        };
        body.push(Line::from(vec![
            Span::styled(format!("{} ", s.name), self.theme.style(Tone::Muted)),
            Span::styled(shown, self.theme.style(Tone::Selected)),
            Span::styled("▌", self.theme.style(Tone::Selected)),
        ]));
        body.push(Line::from(Span::styled(
            t(
                "值只写入 ~/.tango/env：不回显、不写入会话记录、不进模型上下文",
                "The value goes only to ~/.tango/env: not echoed, not in the session log or model context",
            ),
            self.theme.style(Tone::Muted),
        )));
        let title = format!(
            "🔒 {} · {}",
            s.name,
            t("安全输入（掩码）", "secret input (masked)")
        );
        let keys = t("enter 保存 · esc 取消", "enter save · esc cancel").to_string();
        Some((title, keys, body, inner_w))
    }

    /// Rows the masked secret prompt takes inside the box (the rule row + body; 0 when none).
    pub(super) fn secret_panel_height(&self, width: u16) -> u16 {
        match self.secret_view(width) {
            None => 0,
            Some((_, _, body, _)) => (body.len() + 1) as u16,
        }
    }

    /// What a permission request shows inside the input box: its title, the keys on the
    /// rule, and the body rows (what it wants, why, a window of the command, the other keys).
    pub(super) fn perm_view(
        &self,
        width: u16,
        term_h: u16,
    ) -> Option<(String, String, Vec<Line<'static>>, Vec<String>, usize)> {
        let p = self.permission.as_ref()?;
        let inner_w = width.saturating_sub(INPUT_X + 2).max(20) as usize;
        let brief: Vec<Line> = if p.brief.is_empty() {
            Vec::new()
        } else {
            wrap_chat_rows(&[p.brief.clone()], inner_w)
                .into_iter()
                .map(|r| Line::from(Span::styled(r.text, self.theme.style(Tone::Selected))))
                .collect()
        };
        let reason: Vec<Line> = wrap_chat_rows(&[p.reason.clone()], inner_w)
            .into_iter()
            .map(|r| Line::from(Span::styled(r.text, self.theme.style(Tone::Warning))))
            .collect();
        let cmd_rows = wrap_chat_rows(&[p.detail.clone()], inner_w);
        let total = cmd_rows.len();
        // the preview keeps rows for the conversation: at most a quarter of the screen
        let max_rows = PERM_PREVIEW_ROWS.min(term_h as usize / 4).max(1);
        let shown = cmd_rows
            .iter()
            .skip(self.perm_scroll.min(total.saturating_sub(1)))
            .take(max_rows)
            .map(|r| Line::from(Span::styled(r.text.clone(), self.theme.style(Tone::Muted))))
            .collect::<Vec<_>>();
        let mut body: Vec<Line> = Vec::new();
        body.extend(brief);
        body.extend(reason);
        body.push(Line::from(""));
        body.extend(shown);
        // the keys that do not fit the rule go inside, as clickable rows
        let mut keys = vec![match Self::always_hint(p) {
            Some(what) => tr!("a 始终允许（记住 {what}）" | "a always allow (remember {what})"),
            None => t("a 始终允许", "a always allow").to_string(),
        }];
        keys.push(
            t(
                "g 全局始终允许（所有项目）",
                "g always allow, every project",
            )
            .to_string(),
        );
        keys.push(t("c 复制命令", "c copy the command").to_string());
        if total > max_rows {
            keys.push(tr!(
                "↑↓/滚轮 滚动（{}/{} 行）" | "↑↓/wheel scroll ({}/{} lines)",
                self.perm_scroll.min(total.saturating_sub(1)) + 1,
                total
            ));
        }
        let _key_rows = keys.len(); // kept for the shape of the tuple below
        let title = format!("⚠ {} · {}", p.name, t("需要确认", "needs your ok"));
        let rule_keys = t(
            "y 允许 · n 拒绝 · esc 取消",
            "y allow · n deny · esc cancel",
        )
        .to_string();
        Some((title, rule_keys, body, keys, inner_w))
    }

    /// Rows the permission request takes inside the box (0 when there is none).
    pub(super) fn perm_panel_height(&self, width: u16, term_h: u16) -> u16 {
        match self.perm_view(width, term_h) {
            None => 0,
            Some((_, _, body, keys, _)) => (body.len() + keys.len()) as u16,
        }
    }

    /// The input box's side spines and interior tint over `rows`: full-width rows that sit
    /// inside the box (the choices panel's, while it is open).
    /// Rows the standing to-do panel takes (`/todo show`): the open entries and a couple of
    /// kept ideas, capped so the conversation keeps most of the screen. 0 when it is off.
    pub(super) fn todo_panel_height(&self, term_h: u16) -> u16 {
        if !self.todo_persist {
            return 0;
        }
        // a manager (todo, queue, problems or background) holds the box's rule; while one is
        // up the standing panels do not stack a second copy of the same list above it
        if self.todo_manage || self.queue_manage || self.problems_manage || self.background_manage
        {
            return 0;
        }
        // while a question is on screen, the panel would only repeat it: the panel waits
        if self
            .choices
            .as_ref()
            .is_some_and(|_c| !self.choices_collapsed)
        {
            return 0;
        }
        // an empty panel would only eat rows: it appears with its first entry
        let rows = self.todos.len().min(6) + self.someday_items.len().min(3);
        if rows == 0 {
            return 0;
        }
        ((rows as u16) + 2).min(term_h / 4).max(3)
    }

    pub(super) fn input_spines(&self, f: &mut Frame, rows: Rect) {
        if rows.height == 0 || rows.width < 2 {
            return;
        }
        let frame = self.theme.style(Tone::Muted);
        f.render_widget(
            Paragraph::new("").style(Style::default().bg(self.theme.input_bg())),
            Rect {
                x: 1,
                width: rows.width.saturating_sub(2),
                ..rows
            },
        );
        let spine: Vec<Line> = (0..rows.height)
            .map(|_| Line::from(Span::styled("│", frame)))
            .collect();
        f.render_widget(Paragraph::new(spine.clone()), Rect { width: 1, ..rows });
        f.render_widget(
            Paragraph::new(spine),
            Rect {
                x: rows.width - 1,
                width: 1,
                ..rows
            },
        );
    }

    /// The choices panel's key hint, on the input box's rule at the right of its title.
    /// Short on purpose: one row, beside the title, with the keys used most. The own-answer
    /// line under the options says for itself that a written answer is sent with Enter, and
    /// a number followed by Enter is in the handbook.
    pub(super) fn choice_hint(&self) -> String {
        if self.choices.as_ref().is_some_and(|c| c.quick) {
            return t(
                "↑↓/点击/数字 选 · enter 发送 · esc 收起",
                "↑↓/click/number · enter sends · esc hide",
            )
            .to_string();
        }
        if self.choices.as_ref().is_some_and(|c| c.predicted) {
            return t(
                "↑↓/点击 选 · enter 发送 · esc 收起",
                "↑↓/click · enter sends · esc hide",
            )
            .to_string();
        }
        t(
            "↑↓/点击 选 · enter 确认 · esc 收起",
            "↑↓/click · enter confirms · esc hide",
        )
        .to_string()
    }

    /// True while the choices panel shows its own-answer line: the input box hides its draft
    /// and cursor then (the panel carries the typing), and Enter on text that is not an
    /// option number sends it as the answer.
    pub(super) fn own_answer_focused(&self) -> bool {
        self.choices.is_some() && !self.choices_collapsed
    }

    /// True once the conversation has content: anything besides the session banner
    /// and serve notices. The empty-session splash ends here and the wordmark stays.
    pub(super) fn conversation_started(&self) -> bool {
        self.lines
            .iter()
            .any(|l| !l.notice && !l.text.starts_with("tango serve"))
    }

    /// The plain wordmark rows (newline-joined) that lead the chat once the
    /// conversation has started, when the terminal is wide and tall enough for it.
    /// The wordmark is a display-only line: never in `self.lines`, so it is not
    /// saved, exported or replayed when the session is reopened.
    pub(super) fn kept_wordmark(&self) -> Option<String> {
        if !self.conversation_started()
            || (self.chat_inner_w as usize) < App::WORDMARK_W + 4
            || !self.chat_roomy
        {
            return None;
        }
        Some(self.wordmark_lines(self.chat_inner_w as usize).1.join("\n"))
    }

    /// Rows the input's note takes: as many as its text wraps to, within what the screen
    /// can spare (the chat keeps a few rows, the input and the bars keep theirs). Wraps
    /// the text here, at the width it will be drawn, and forgets nothing on a resize.
    pub(super) fn input_note_height(&mut self, term_h: u16, term_w: u16) -> u16 {
        let Some(note) = self.input_note.as_mut() else {
            return 0;
        };
        let inner = term_w.saturating_sub(4).max(10) as usize;
        if note.rows_w != inner || note.rows.is_empty() {
            note.rows = wrap_chat_rows(&[note.text.clone()], inner)
                .into_iter()
                .map(|r| r.text)
                .collect();
            note.rows_w = inner;
        }
        let want = note.rows.len() as u16 + 2;
        // at most half the screen: the conversation stays readable beside it, and a text
        // longer than that is scrolled, not squeezed in
        let h = want.min(term_h / 2).max(4);
        note.visible = h.saturating_sub(2) as usize;
        note.scroll = note
            .scroll
            .min(note.rows.len().saturating_sub(note.visible));
        h
    }
}
