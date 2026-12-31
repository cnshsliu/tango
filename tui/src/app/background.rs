use super::*;

impl App {
    pub(super) fn close_background_center(&mut self) {
        self.background_manage = false;
        self.background_scroll = 0;
        self.background_buttons.clear();
        self.background_rows.clear();
    }

    /// Running **job** items only — services, watchers and persistent resources stay out of
    /// the badge and the pinned strip, but remain visible and manageable in the panel.
    pub(super) fn background_running_count(&self) -> usize {
        self.background_items
            .values()
            .filter(|i| i.status == BgStatus::Running && !i.is_resource())
            .count()
    }

    /// Whether the screen needs a fast drawing beat: a running turn (thinking wave) or
    /// live background work with animations enabled (spinner + elapsed clock in the strip).
    pub fn wants_animation(&self) -> bool {
        self.animations && (self.busy || self.background_running_count() > 0)
    }

    /// Running **job** items in the same newest-first order as the Background Center's Running
    /// section, for the pinned strip above the input box. Services, watchers and persistent
    /// resources are excluded — they stay only in the panel.
    pub(super) fn background_running_items(&self) -> Vec<&BgWorkItem> {
        let mut items: Vec<&BgWorkItem> = self
            .background_items
            .values()
            .filter(|i| i.status == BgStatus::Running && !i.is_resource())
            .collect();
        items.sort_by(|a, b| {
            b.started_at
                .cmp(&a.started_at)
                .then_with(|| a.uid.cmp(&b.uid))
        });
        items
    }

    /// A moving glyph for a live background row: braille spinner while animations are on
    /// (the same 120ms beat as the thinking bar), the static running icon when off or in
    /// deterministic tests.
    pub(super) fn background_running_spinner(&self) -> &'static str {
        if !self.animations {
            return Self::background_status_icon(BgStatus::Running, self.ascii);
        }
        if self.ascii {
            const FRAMES: [&str; 4] = ["|", "/", "-", "\\"];
            let i = ((self.think_frame / 2) % FRAMES.len() as u128) as usize;
            FRAMES[i]
        } else {
            const FRAMES: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];
            let i = ((self.think_frame / 2) % FRAMES.len() as u128) as usize;
            FRAMES[i]
        }
    }

    /// How long a running item has been alive (`42s`, `3m05s`); empty when its start time
    /// cannot be parsed.
    pub(super) fn background_elapsed_text(&self, it: &BgWorkItem) -> String {
        let Some(start_ms) = tango_core::liveness::parse_iso_ms(&it.started_at) else {
            return String::new();
        };
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as f64)
            .unwrap_or(start_ms);
        let secs = ((now_ms - start_ms) / 1000.0).max(0.0) as u64;
        Self::fmt_elapsed(secs)
    }

    /// Rows the pinned running-backgrounds strip above the input takes. Hidden while a
    /// manager or a pending question owns the box / its rule (the same policy as the
    /// standing to-do panel) and when nothing is running.
    pub(super) fn background_running_panel_height(&self, term_h: u16) -> u16 {
        if self.background_manage
            || self.todo_manage
            || self.queue_manage
            || self.problems_manage
        {
            return 0;
        }
        if self
            .choices
            .as_ref()
            .is_some_and(|_c| !self.choices_collapsed)
        {
            return 0;
        }
        let n = self.background_running_items().len();
        if n == 0 {
            return 0;
        }
        let rows = n.min(3) as u16;
        (rows + 2).min(term_h / 4).max(3)
    }

    /// Unread **finished job** items, the way the default panel would show them: the badge
    /// speaks for the panel, so the same directory filter applies — unread finished
    /// work outside this directory waits for `d`, like the panel's unread section.
    /// `background_all_dirs` does not widen the badge: it describes the view you get
    /// by clicking it. Services, watchers and persistent resources are excluded entirely
    /// from the badge (running or finished) — they only live in the panel.
    ///
    /// Returns `(failed, finished)` unread counts in this directory: a failed row draws
    /// `✗`, every other unread finish (an unhandled `notify` completion) draws `✓`.
    pub(super) fn background_attention_counts(&self) -> (usize, usize) {
        let mut failed = 0;
        let mut finished = 0;
        for i in self.background_items.values() {
            if i.status == BgStatus::Running || !i.unread || i.is_resource() {
                continue;
            }
            if let Some(cwd) = &self.serve_cwd {
                if i.cwd != cwd.to_string_lossy() {
                    continue;
                }
            }
            if i.status == BgStatus::Failed {
                failed += 1;
            } else {
                finished += 1;
            }
        }
        (failed, finished)
    }

    /// The BG label on the input rule: what opening the Center would show you — how many
    /// tasks are running (everywhere) and how many finished ones ask for your attention
    /// (`✗` failures, `✓` unhandled `notify` results in this directory), e.g.
    /// `BG ▶2 · ✗1`. A finish that simply folds into the model's next turn is not counted
    /// here; the `⏳` status line speaks for those.
    pub(super) fn background_badge_text(&self) -> Option<String> {
        let running = self.background_running_count();
        let (failed, finished) = self.background_attention_counts();
        let (play, cross, tick) = if self.ascii {
            ("*", "x", "v")
        } else {
            ("▶", "✗", "✓")
        };
        let mut parts: Vec<String> = Vec::new();
        if running > 0 {
            parts.push(format!("{play}{running}"));
        }
        if failed > 0 {
            parts.push(format!("{cross}{failed}"));
        }
        if finished > 0 {
            parts.push(format!("{tick}{finished}"));
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!("BG {}", parts.join(" · ")))
        }
    }

    pub(super) fn background_badge_visible(&self) -> bool {
        self.background_badge_text().is_some()
    }

    /// Running items always show; finished ones respect the directory filter (history
    /// defaults to the session cwd unless `d` asked for all directories).
    pub(super) fn background_item_visible(&self, it: &BgWorkItem) -> bool {
        if it.status == BgStatus::Running || self.background_all_dirs {
            return true;
        }
        match &self.serve_cwd {
            Some(cwd) => it.cwd == cwd.to_string_lossy(),
            None => true,
        }
    }

    pub(super) fn background_status_icon(status: BgStatus, ascii: bool) -> &'static str {
        match status {
            BgStatus::Running => {
                if ascii {
                    "*"
                } else {
                    "▶"
                }
            }
            BgStatus::Done => "✓",
            BgStatus::Failed => "✗",
            BgStatus::Stopped => {
                if ascii {
                    "-"
                } else {
                    "■"
                }
            }
            BgStatus::Unknown => "?",
        }
    }

    pub(super) fn background_kind_label(kind: BgKind) -> &'static str {
        match kind {
            BgKind::Process => "sh",
            BgKind::Bg => "bg",
            BgKind::Subagent => "sub",
            BgKind::Task => "task",
        }
    }

    /// The panel's drawn lines: Running / Services / Unread finished / History sections,
    /// each row an item uid. Running ignores directory filtering; history defaults to the cwd.
    pub(super) fn background_panel_rows(&self) -> Vec<BgPanelRow> {
        let mut items: Vec<&BgWorkItem> = self
            .background_items
            .values()
            .filter(|it| self.background_item_visible(it))
            .filter(|it| match self.background_filter {
                BgFilter::All => true,
                BgFilter::Running => it.status == BgStatus::Running,
                BgFilter::Failed => it.status == BgStatus::Failed,
            })
            .collect();
        items.sort_by(|a, b| {
            b.started_at
                .cmp(&a.started_at)
                .then_with(|| a.uid.cmp(&b.uid))
        });
        let running_jobs: Vec<&BgWorkItem> = items
            .iter()
            .copied()
            .filter(|i| i.status == BgStatus::Running && !i.is_resource())
            .collect();
        let services: Vec<&BgWorkItem> = items
            .iter()
            .copied()
            .filter(|i| i.status == BgStatus::Running && i.is_resource())
            .collect();
        let unread: Vec<&BgWorkItem> = items
            .iter()
            .copied()
            .filter(|i| i.status != BgStatus::Running && i.unread)
            .collect();
        let history: Vec<&BgWorkItem> = items
            .iter()
            .copied()
            .filter(|i| i.status != BgStatus::Running && !i.unread)
            .collect();
        let mut rows = Vec::new();
        if !running_jobs.is_empty() {
            rows.push(BgPanelRow::Section(tr!(
                "运行中 ({})" | "Running ({})",
                running_jobs.len()
            )));
            rows.extend(running_jobs.iter().map(|i| BgPanelRow::Item(i.uid.clone())));
        }
        if !services.is_empty() {
            rows.push(BgPanelRow::Section(tr!(
                "服务/资源 ({})" | "Services/Resources ({})",
                services.len()
            )));
            rows.extend(services.iter().map(|i| BgPanelRow::Item(i.uid.clone())));
        }
        if !unread.is_empty() {
            rows.push(BgPanelRow::Section(tr!(
                "新的完成 ({})" | "Unread finished ({})",
                unread.len()
            )));
            rows.extend(unread.iter().map(|i| BgPanelRow::Item(i.uid.clone())));
        }
        if !history.is_empty() {
            rows.push(BgPanelRow::Section(tr!(
                "历史 ({})" | "History ({})",
                history.len()
            )));
            rows.extend(history.iter().map(|i| BgPanelRow::Item(i.uid.clone())));
        }
        rows
    }

    pub(super) fn background_visible_uids(&self) -> Vec<String> {
        self.background_panel_rows()
            .into_iter()
            .filter_map(|r| match r {
                BgPanelRow::Item(uid) => Some(uid),
                BgPanelRow::Section(_) => None,
            })
            .collect()
    }

    /// The panel line (section headers included) of the selected item, if any.
    pub(super) fn background_selected_line(&self) -> Option<usize> {
        let uids = self.background_visible_uids();
        let sel = self.background_sel.min(uids.len().saturating_sub(1));
        let want = uids.get(sel)?;
        let mut item_i = 0usize;
        for (ri, row) in self.background_panel_rows().iter().enumerate() {
            if let BgPanelRow::Item(uid) = row {
                if item_i == sel && uid == want {
                    return Some(ri);
                }
                item_i += 1;
            }
        }
        None
    }

    /// Scroll the window just enough to bring the selected row into view — used after
    /// keyboard navigation. The wheel scrolls the window alone and leaves the selection.
    pub(super) fn background_scroll_to_sel(&mut self) {
        let Some(line) = self.background_selected_line() else {
            return;
        };
        let total = self.background_panel_rows().len();
        let page = self.background_page.max(1);
        let max_start = total.saturating_sub(page);
        let start = self.background_scroll.min(max_start);
        self.background_scroll = if line < start {
            line
        } else if line >= start + page {
            (line + 1 - page).min(max_start)
        } else {
            start
        };
    }

    /// Keep the keyboard/wheel selection inside the visible list. Shared by every
    /// reply and change that can shrink it — a stop under the Running filter empties
    /// the list, a narrower list reply, a cleared cache — so a stale stored index
    /// never sits above (or below) the rows on screen.
    pub(super) fn background_normalize_sel(&mut self) {
        let n = self.background_visible_uids().len();
        self.background_sel = self.background_sel.min(n.saturating_sub(1));
    }

    /// Put the ❯ back on the row it was on (by uid) after a cache change reordered the
    /// panel, or clamp the index when that row is gone.
    pub(super) fn background_keep_selection(&mut self, uid: Option<String>) {
        let uids = self.background_visible_uids();
        self.background_sel = match uid.and_then(|u| uids.iter().position(|x| *x == u)) {
            Some(pos) => pos,
            None => self.background_sel.min(uids.len().saturating_sub(1)),
        };
    }

    /// The latest stage line of a running background task worker, if its child emitted
    /// progress this session. Keyed by the worker's child session id.
    pub(super) fn background_progress_stage(&self, it: &BgWorkItem) -> Option<&str> {
        let sid = it.session_id.as_deref()?;
        let p = self.background_progress.get(sid)?;
        (!p.stage.trim().is_empty()).then_some(p.stage.as_str())
    }

    /// The one-line chat notice for a live finish: ✓ for Done, ✗ for Failed/Stopped/Unknown,
    /// the display id and the redacted title — never the log. Redacted like the other
    /// notices serve sends, so a title that echoed a secret is not shown raw.
    pub(super) fn background_finish_notice(item: &BgWorkItem) -> (String, String) {
        let id = if item.id.is_empty() {
            item.uid.as_str()
        } else {
            item.id.as_str()
        };
        let head = match item.status {
            BgStatus::Done => tr!("✓ 后台 {id} 完成：" | "✓ background {id} done: "),
            BgStatus::Failed => tr!("✗ 后台 {id} 失败：" | "✗ background {id} failed: "),
            BgStatus::Stopped => tr!("✗ 后台 {id} 已停止：" | "✗ background {id} stopped: "),
            _ => tr!("✗ 后台 {id} 已结束（状态未知）：" | "✗ background {id} ended (unknown status): "),
        };
        let secrets = tango_core::redact::known_secrets();
        (tango_core::redact::redact_text(&head, &secrets),
         tango_core::redact::redact_text(&item.title, &secrets))
    }

    /// A live Background Center transition from serve's `background` frame. The item is in
    /// the cache, the badge and the panel at once:
    /// - `started`: the item (running) appears, no chat notice;
    /// - `finished`: a finish of live work (its `started` frame was seen this session, or
    ///   the cache knew it as Running) appends one ✓/✗ notice and takes serve's own `unread`
    ///   answer on the frame's item (only a failure or an unhandled `notify` completion is
    ///   unread; a `continue` finish, a task/subagent summary and a stop go straight to
    ///   History); a finish for old history, or a repeated `finished` frame for the same uid,
    ///   updates the cache quietly — nothing new turns unread, no notice. A live `continue`
    ///   finish also queues its uid for one batched `background_reconcile` at the next safe
    ///   boundary.
    pub(super) fn handle_background_event(&mut self, bg: &tango_client::frame::Background) {
        let event = bg.event.as_deref().unwrap_or("");
        if event != "started" && event != "finished" {
            return;
        }
        let Ok(mut item) = serde_json::from_value::<BgWorkItem>(bg.item.clone()) else {
            // a malformed frame is a serve hiccup: keep the cache and the chat as they are
            return;
        };
        if item.uid.is_empty() {
            return;
        }
        let sel = self
            .background_visible_uids()
            .get(self.background_sel)
            .cloned();
        let uid = item.uid.clone();
        if event == "started" {
            item.unread = false;
            self.background_items.insert(uid.clone(), item);
            self.background_live.insert(uid.clone());
            self.background_finished.remove(&uid);
            self.background_keep_selection(sel);
            return;
        }
        // finished: only a live transition can be unread — the item was known Running in the
        // cache, or its `started` frame was seen this session
        let was_live = self.background_live.remove(&uid)
            || self
                .background_items
                .get(&uid)
                .is_some_and(|i| i.status == BgStatus::Running);
        // a repeated `finished` frame for the same uid: keep the unread state as it is
        // now (a row the user read stays read) and never append a second notice
        let duplicate = !self.background_finished.insert(uid.clone());
        if was_live && !duplicate && bg.pending_reconcile
            && item.on_complete == tango_core::background::OnComplete::Continue
            && matches!(item.status, BgStatus::Done | BgStatus::Failed)
        {
            self.background_reconcile_pending.insert(uid.clone());
            // A fresh completion can recover an exhausted retry budget, but
            // must never undo an explicit interrupt or a restart barrier.
            if self.background_retry_attempts >= 3 {
                self.background_wait_prompt = false;
            }
            self.background_retry_attempts = 0;
            self.background_retry = None;
        }
        item.unread = if duplicate {
            self.background_items.get(&uid).is_some_and(|i| i.unread)
        } else {
            // serve decides whether a live finish is unread (a failure or an unhandled
            // `notify` completion) and stamps the frame's item with that answer; never drop
            // a persisted marker a `background_list` reply already carried into the cache
            item.unread
                || self
                    .background_items
                    .get(&uid)
                    .is_some_and(|i| i.unread)
        };
        // one completion notice per item: the serve still sends its own richer chat notice
        // for /subagent (`notify_subtask`) and task workers (`task_done`), so the frame
        // notice is only for the kinds that have none — a shell process and a /bg task
        let frame_notice = matches!(item.kind, BgKind::Process | BgKind::Bg);
        let notice = (was_live && !duplicate && frame_notice)
            .then(|| Self::background_finish_notice(&item));
        let done = item.status == BgStatus::Done;
        if let Some(sid) = &item.session_id {
            self.background_progress.remove(sid);
        }
        self.background_items.insert(uid, item);
        self.background_keep_selection(sel);
        if let Some((head, command)) = notice {
            let tone = if done { Tone::Success } else { Tone::Warning };
            // Keep a single source row. `call` is available to the full viewer even
            // at density 2, and `frame` refits the preview when the terminal resizes.
            self.push_tool(format!("{head}{}", fit_call(&command, BRIEF_CHARS)), tone, None);
            if let Some(line) = self.lines.last_mut() {
                line.notice = true;
                line.frame = Some((head, " · Ctrl+O".into()));
                line.call = Some(command);
            }
            self.jump_to_bottom();
        }
    }

    /// Where a typed `/stop <arg>` should go, judged against the cached Background
    /// Center list — the same model the panel's 停止 stops from:
    /// - an exact uid wins (uids are the map's keys, so at most one);
    /// - one cached row with that display id → that row;
    /// - several rows sharing the id (display ids like `p1` restart with serve, and
    ///   history keeps the old ones): the uniquely Running row wins — else the id is
    ///   ambiguous and nothing is stopped (`Ambiguous`, the caller says so);
    /// - nothing cached → `Uncached`, the registry stop path (what `tango bg` tasks
    ///   answer to) stays in charge.
    pub(super) fn background_stop_target(&self, arg: &str) -> BgStopTarget {
        if let Some(it) = self.background_items.get(arg) {
            return BgStopTarget::Uid(it.uid.clone());
        }
        let by_id: Vec<&BgWorkItem> = self
            .background_items
            .values()
            .filter(|i| i.id == arg)
            .collect();
        match by_id.len() {
            0 => BgStopTarget::Uncached,
            1 => BgStopTarget::Uid(by_id[0].uid.clone()),
            _ => {
                let mut running = by_id.iter().filter(|i| i.status == BgStatus::Running);
                match (running.next(), running.next()) {
                    (Some(one), None) => BgStopTarget::Uid(one.uid.clone()),
                    (None, None) => BgStopTarget::NoRunning,
                    _ => BgStopTarget::Ambiguous,
                }
            }
        }
    }

    pub(super) fn background_row_actions(&self, it: &BgWorkItem) -> Vec<(String, BgAction)> {
        let mut actions = vec![(
            t("[日志]", "[Log]").to_string(),
            BgAction::Log(it.uid.clone()),
        )];
        if it.session_id.as_deref().is_some_and(|s| !s.is_empty()) {
            actions.push((
                t("[会话]", "[Chat]").to_string(),
                BgAction::Session(it.uid.clone()),
            ));
        }
        // Services, watchers and persistent resources can still be stopped, even if they
        // are excluded from the Running badge/count.
        if it.status == BgStatus::Running {
            actions.push((
                t("[停止]", "[Stop]").to_string(),
                BgAction::Stop(it.uid.clone()),
            ));
        }
        if it.unread {
            actions.push((
                t("[已读]", "[Read]").to_string(),
                BgAction::MarkRead(it.uid.clone()),
            ));
        }
        if it.worktree.as_deref().is_some_and(|w| !w.is_empty()) {
            actions.push((
                t("[工作树]", "[Worktree]").to_string(),
                BgAction::Worktree(it.uid.clone()),
            ));
        }
        actions
    }

    pub(super) fn background_manage_height(&self, term_h: u16) -> u16 {
        if !self.background_manage {
            return 0;
        }
        let rows = self.background_panel_rows().len().max(1) as u16;
        rows.min(term_h / 3).max(3)
    }

    pub(super) fn background_manage_title(&self) -> String {
        let filter = match self.background_filter {
            BgFilter::All => t("全部", "all"),
            BgFilter::Running => t("运行中", "running"),
            BgFilter::Failed => t("失败", "failed"),
        };
        let dirs = if self.background_all_dirs {
            tr!(" · 所有目录" | " · all dirs")
        } else {
            String::new()
        };
        tr!(
            "后台中心 ({}) · {filter}{dirs}" | "Background ({}) · {filter}{dirs}",
            self.background_items.len()
        )
    }

    pub(super) fn background_manage_keys(&self) -> String {
        t(
            "↑↓ 选 · enter 日志 · c 会话 · s 停止 · r 已读 · w 工作树 · f 筛选 · d 目录 · esc 退出",
            "↑↓ pick · enter log · c chat · s stop · r read · w worktree · f filter · d dirs · esc close",
        )
        .to_string()
    }

    pub(super) fn background_action(&mut self, serve: &mut Serve, action: BgAction) {
        match action {
            BgAction::Log(uid) => {
                // a shell process always carries a log file (its bgresults file; serve
                // reads the live buffer first), and a bg/subagent row carries its log.
                // A task row whose registry line lost its logFile has nothing to show:
                // say so instead of sending background_show for an empty tail
                let logged = self
                    .background_items
                    .get(&uid)
                    .and_then(|i| i.log_file.as_deref())
                    .is_some_and(|l| !l.is_empty());
                if logged {
                    let id = serve.command("background_show", vec![("uid", Value::String(uid))]);
                    self.pending.push((id, Pending::BackgroundShow));
                } else {
                    self.push(t("该任务没有日志", "This item has no log"), Tone::Muted);
                }
            }
            BgAction::Session(uid) => {
                // switching sessions tears down the current stream, pending replies and
                // serve child, and /back restores navigation, not the interrupted round:
                // while a turn runs, refuse the switch instead of silently killing it
                if self.busy {
                    self.push(
                        t(
                            "回合进行中，结束后再切换会话",
                            "A turn is running; switch sessions after it ends",
                        ),
                        Tone::Muted,
                    );
                    return;
                }
                let session = self
                    .background_items
                    .get(&uid)
                    .and_then(|i| i.session_id.clone())
                    .filter(|s| !s.is_empty());
                if let Some(session) = session {
                    // the plan's surface: open the session itself (/resume), not a
                    // static preview. serve resolves the id first, so a miss or an
                    // ambiguous prefix is an error line instead of a dead child, and
                    // /back walks back to the session you came from
                    self.run_slash(&format!("/resume {session}"), serve);
                } else {
                    self.push(
                        t("该任务没有关联会话", "This item has no session"),
                        Tone::Muted,
                    );
                }
            }
            BgAction::Stop(uid) => {
                let id = serve.command("background_stop", vec![("uid", Value::String(uid))]);
                self.pending.push((id, Pending::BackgroundStop));
            }
            BgAction::MarkRead(uid) => {
                // clear locally at once: the row leaves 新的完成 and the badge drops without
                // waiting for the reply (the reply confirms the uids serve saved). When the
                // ❯ sat on this row, follow it to its new place (新的完成 → 历史).
                let selected = self
                    .background_visible_uids()
                    .get(self.background_sel)
                    .cloned();
                if let Some(item) = self.background_items.get_mut(&uid) {
                    item.unread = false;
                }
                if selected.as_deref() == Some(uid.as_str()) {
                    // the ❯ sat on the row that just moved (新的完成 → 历史): follow it
                    self.background_keep_selection(Some(uid.clone()));
                    self.background_scroll_to_sel();
                } else {
                    self.background_normalize_sel();
                }
                let id =
                    serve.command("background_mark_read", vec![("uid", Value::String(uid))]);
                self.pending.push((id, Pending::BackgroundMarkRead));
            }
            BgAction::Worktree(uid) => {
                match self
                    .background_items
                    .get(&uid)
                    .and_then(|i| i.worktree.clone())
                    .filter(|w| !w.is_empty())
                {
                    Some(path) => self.open_dir(&path),
                    None => self.push(
                        t("该任务没有工作树", "This item has no worktree"),
                        Tone::Muted,
                    ),
                }
            }
        }
    }

    /// Keys of the Background Center manager: ↑↓/j k and 1-9 pick a row, enter opens its
    /// log, c session, s stop, r mark read, w worktree, f cycles the status filter, d
    /// toggles all directories, esc/q closes. `/` steps it aside for the input box.
    pub(super) fn background_key(&mut self, serve: &mut Serve, k: crossterm::event::KeyEvent) -> bool {
        let uids = self.background_visible_uids();
        let n = uids.len();
        let sel = self.background_sel.min(n.saturating_sub(1));
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => self.close_background_center(),
            KeyCode::Up | KeyCode::Char('k') => {
                self.background_sel = sel.saturating_sub(1);
                self.background_scroll_to_sel();
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.background_sel = (sel + 1).min(n.saturating_sub(1));
                self.background_scroll_to_sel();
            }
            KeyCode::Char(c @ '1'..='9') => {
                let i = c as usize - '1' as usize;
                if i < n {
                    self.background_sel = i;
                    self.background_scroll_to_sel();
                }
            }
            KeyCode::Enter | KeyCode::Char('l') if n > 0 => {
                self.background_action(serve, BgAction::Log(uids[sel].clone()))
            }
            KeyCode::Char('c') if n > 0 => {
                self.background_action(serve, BgAction::Session(uids[sel].clone()))
            }
            // the keyboard matches the row's buttons: stop only a running row, read
            // only an unread one — a finished row draws neither button
            KeyCode::Char('s') if n > 0
                && self
                    .background_items
                    .get(&uids[sel])
                    .is_some_and(|i| i.status == BgStatus::Running) =>
            {
                self.background_action(serve, BgAction::Stop(uids[sel].clone()))
            }
            KeyCode::Char('r') if n > 0
                && self.background_items.get(&uids[sel]).is_some_and(|i| i.unread) =>
            {
                self.background_action(serve, BgAction::MarkRead(uids[sel].clone()))
            }
            KeyCode::Char('w') if n > 0 => {
                self.background_action(serve, BgAction::Worktree(uids[sel].clone()))
            }
            KeyCode::Char('f') => {
                self.background_filter = self.background_filter.next();
                self.background_sel = 0;
                self.background_scroll = 0;
            }
            KeyCode::Char('d') => {
                self.background_all_dirs = !self.background_all_dirs;
                self.background_sel = 0;
                self.background_scroll = 0;
                // the panel is already open: this refresh only widens the cache
                self.request_background_list(serve, false);
            }
            KeyCode::Char('/') => {
                self.close_background_center();
                return false;
            }
            _ => {}
        }
        true
    }

    pub(super) fn background_reconcile_safe(&self) -> bool {
        self.background_user_prompted
            && self.prompt_sent
            && !self.busy
            && self.background_reconcile_id.is_none()
            && self.background_reconcile_inflight.is_empty()
            && self.input.is_empty()
            && self.images.is_empty()
            && self.permission.is_none()
            && self.picker.is_none()
            && self.popup.is_none()
            && self.viewer.is_none()
            && self.prompt_menu.is_none()
            // Predicted replies are hints, not unanswered user decisions.
            && self.choices.as_ref().is_none_or(|c| c.predicted)
            && self.secret.is_none()
            && self.full_access.is_none()
            && self.modal_rect.is_none()
            && self.vim_command.is_none()
            && self.nvim_request.is_none()
            && self.restart.is_none()
            && self.respawn.is_none()
            && !self.quit
            && !self.todo_manage
            && !self.queue_manage
            && !self.problems_manage
            && !self.background_manage
            && self.deferred.is_empty()
            && self.local_queue.is_empty()
            && self.steering.is_empty()
    }

    pub(super) fn background_retry_delay(attempt: u8) -> std::time::Duration {
        std::time::Duration::from_secs(match attempt {
            0 | 1 => 2,
            2 => 4,
            3 => 8,
            4 => 16,
            _ => 30,
        })
    }

    pub(super) fn note_user_prompt_sent(&mut self) {
        self.prompt_sent = true;
        self.background_user_prompted = true;
        self.background_wait_prompt = false;
        self.background_retry = None;
        self.background_retry_attempts = 0;
        // the server's next prompt turn claims these pending continue receipts and rides them
        // as harness context; keep them only until that turn's outcome is known
        let pending = std::mem::take(&mut self.background_reconcile_pending);
        self.background_ride_uids.extend(pending);
    }

    pub(super) fn set_background_status_line(&mut self, text: String, tone: Tone) {
        if let Some(i) = self.background_reconcile_line
            && let Some(line) = self.lines.get_mut(i)
        {
            line.text = text;
            line.tone = tone;
            line.notice = true;
            return;
        }
        self.push(text, tone);
        if let Some(line) = self.lines.last_mut() {
            line.notice = true;
        }
        self.background_reconcile_line = Some(self.lines.len().saturating_sub(1));
    }

    pub(super) fn maybe_reconcile_background(&mut self, serve: &mut Serve) {
        if self.background_reconcile_pending.is_empty()
            || self.background_wait_prompt
            || self.background_reconcile_id.is_some()
            || !self.background_reconcile_safe()
        {
            return;
        }
        if self.background_retry.is_some_and(|at| std::time::Instant::now() < at) {
            return;
        }
        if self.choices.as_ref().is_some_and(|c| c.predicted) {
            self.choices = None;
            self.choices_collapsed = false;
        }
        // Do not overwrite a previous batch's summary far back in the transcript.
        if self.background_retry_attempts == 0 {
            self.background_reconcile_line = None;
        }
        let batch = std::mem::take(&mut self.background_reconcile_pending);
        let count = batch.len();
        let uids: Vec<Value> = batch.iter().map(|uid| json!(uid)).collect();
        let id = serve.command(
            "background_reconcile",
            vec![("uids", json!(uids)), ("waitForOutcome", json!(true))],
        );
        self.background_reconcile_inflight = batch;
        self.background_reconcile_id = Some(id);
        self.pending.push((id, Pending::BackgroundReconcile));
        self.busy = true;
        self.turn_started = Some(std::time::Instant::now());
        self.turn_chars = 0;
        self.last_output = self.turn_started;
        self.last_kind = None;
        self.last_retry = None;
        self.current_prompt = Some(t("后台结果处理", "Background results").to_string());
        let text = tr!(
            "⟳ 正在处理 {count} 项后台结果…" | "⟳ Processing {count} background result(s)…"
        );
        self.set_background_status_line(text, Tone::Muted);
    }

    pub(super) fn finish_background_reconcile(&mut self, serve: &mut Serve, ok: bool, d: &Value) {
        let batch = std::mem::take(&mut self.background_reconcile_inflight);
        self.background_reconcile_id = None;
        let count = batch.len();
        self.busy = false;
        self.turn_started = None;
        self.turn_chars = 0;
        self.current_prompt = None;
        self.last_kind = None;
        self.last_retry = None;
        self.running_tools.clear();
        self.tool_args.clear();

        if ok && d["started"] == json!(false) {
            match d["reason"].as_str().unwrap_or("") {
                "notify-only" => {
                    self.background_reconcile_pending.retain(|uid| !batch.contains(uid));
                    self.background_retry = None;
                    self.background_retry_attempts = 0;
                    self.set_background_status_line(
                        t("后台结果已处理，无需再次运行", "Background results already handled").to_string(),
                        Tone::Muted,
                    );
                }
                "restart" => {
                    self.background_reconcile_pending.extend(batch);
                    self.background_retry_attempts = 0;
                    self.background_wait_prompt = true;
                    self.background_retry = None;
                    let text = tr!(
                        "⏳ {count} 项后台结果等你下次提问时一并处理"
                            | "⏳ {count} background result(s) wait for your next prompt"
                    );
                    self.set_background_status_line(text, Tone::Muted);
                }
                _ => {
                    self.background_reconcile_pending.extend(batch);
                    self.background_retry_attempts =
                        self.background_retry_attempts.saturating_add(1).min(5);
                    let delay = Self::background_retry_delay(self.background_retry_attempts);
                    self.background_retry = Some(std::time::Instant::now() + delay);
                    let text = tr!(
                        "⏳ {count} 项后台结果待处理，稍后自动继续…"
                            | "⏳ {count} background result(s) pending; will retry…"
                    );
                    self.set_background_status_line(text, Tone::Muted);
                }
            }
        } else if ok && d["completed"] == json!(true) {
            self.background_reconcile_pending.retain(|uid| !batch.contains(uid));
            self.background_retry = None;
            self.background_retry_attempts = 0;
            self.background_wait_prompt = false;
            // A successful model turn is not evidence that the jobs succeeded.
            let mut succeeded = 0;
            let mut failed = Vec::new();
            let mut other = 0;
            for uid in &batch {
                match self.background_items.get(uid) {
                    Some(item) if item.status == BgStatus::Done => succeeded += 1,
                    Some(item) if item.status == BgStatus::Failed => failed.push(item.id.as_str()),
                    _ => other += 1,
                }
            }
            let running = self.background_running_count();
            let mut text = tr!("后台结果已处理 · 成功 {succeeded}" | "Background results handled · {succeeded} succeeded");
            if !failed.is_empty() {
                let n = failed.len();
                let ids = failed[..n.min(4)].join(", ");
                text += &tr!(" · 失败 {n}（{ids}） · /tasks 查看日志" | " · {n} failed ({ids}) · /tasks for logs");
            }
            if other > 0 {
                text += &tr!(" · 已停止或未知 {other}" | " · {other} stopped or unknown");
            }
            if running > 0 {
                text += &tr!(" · 仍在运行 {running} 项" | " · {running} still running");
            }
            if failed.is_empty() && other == 0 {
                self.set_background_status_line(format!("✓ {text}"), Tone::Success);
            } else {
                self.set_background_status_line(format!("! {text}"), Tone::Warning);
            }
        } else {
            self.background_reconcile_pending.extend(batch);
            if d["interrupted"] == json!(true) {
                self.background_retry_attempts = 0;
                self.background_wait_prompt = true;
                self.background_retry = None;
                let text = tr!(
                    "⏸ {count} 项后台结果已保留，下次提问时一并处理"
                        | "⏸ {count} background result(s) kept for your next prompt"
                );
                self.set_background_status_line(text, Tone::Muted);
            } else {
                self.background_retry_attempts =
                    self.background_retry_attempts.saturating_add(1);
                if self.background_retry_attempts >= 3 {
                    self.background_wait_prompt = true;
                    self.background_retry = None;
                    let text = tr!(
                        "！{count} 项后台结果暂未处理，已保留；下次提问或新的完成后会再试"
                            | "! {count} background result(s) not handled yet; kept for the next prompt or completion"
                    );
                    self.set_background_status_line(text, Tone::Warning);
                } else {
                    let delay = Self::background_retry_delay(self.background_retry_attempts);
                    self.background_retry = Some(std::time::Instant::now() + delay);
                    let text = tr!(
                        "！{count} 项后台结果处理失败，稍后自动重试…"
                            | "! {count} background result(s) failed; will retry…"
                    );
                    self.set_background_status_line(text, Tone::Warning);
                }
            }
        }
        // prompts queued locally while the automatic turn ran go first
        self.turn_over(serve);
        self.maybe_reconcile_background(serve);
    }

    // ---------- Background Center ----------

    /// Ask serve for the unified background list; the reply fills `background_items`.
    /// `open` rides the request: only this reply opens the manager (/tasks), while a
    /// cache-only refresh (hello, /bg, `d`) never opens or closes anything.
    pub(super) fn request_background_list(&mut self, serve: &mut Serve, open: bool) {
        let extra = if self.background_all_dirs {
            vec![("allDirs", Value::Bool(true))]
        } else {
            vec![]
        };
        let id = serve.command("background_list", extra);
        self.pending.push((id, Pending::BackgroundList { open }));
    }
}
