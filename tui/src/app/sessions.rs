use super::*;

impl App {
    /// The arguments for a session-manager list request (one place so the initial open, the
    /// filter keys, paging and the bulk plan all ask serve for the same rows).
    pub(super) fn sessions_args(
        limit: usize,
        offset: usize,
        idle: Option<u64>,
        state: &str,
        sort: &str,
        cwd: Option<&str>,
        branch: Option<&str>,
        search: Option<&str>,
    ) -> Vec<(&'static str, Value)> {
        let mut args: Vec<(&'static str, Value)> = vec![
            ("limit", Value::from(limit as u64)),
            ("offset", Value::from(offset as u64)),
        ];
        if let Some(d) = idle {
            args.push(("idleDays", Value::from(d as f64)));
        }
        if !state.is_empty() {
            args.push(("state", Value::String(state.to_string())));
        }
        if !sort.is_empty() {
            args.push(("sort", Value::String(sort.to_string())));
        }
        if let Some(c) = cwd.filter(|c| !c.is_empty()) {
            args.push(("cwdFilter", Value::String(c.to_string())));
        }
        if let Some(b) = branch.filter(|b| !b.is_empty()) {
            args.push(("branchFilter", Value::String(b.to_string())));
        }
        if let Some(s) = search.filter(|s| !s.is_empty()) {
            args.push(("search", Value::String(s.to_string())));
        }
        args
    }

    /// What the session manager asks serve for right now, from the open picker's filters.
    pub(super) fn sessions_args_for(&self, offset: usize) -> Vec<(&'static str, Value)> {
        let Some(p) = self.picker.as_ref() else {
            return Self::sessions_args(200, offset, None, "", "activity", None, None, None);
        };
        let cwd = if p.all_projects {
            String::new()
        } else {
            p.cwd_filter()
        };
        let branch = if p.branch_only {
            p.branch_filter()
        } else {
            String::new()
        };
        let search = p.query.trim().to_string();
        Self::sessions_args(
            200,
            offset,
            p.session_idle,
            &p.session_state,
            &p.session_sort,
            Some(&cwd),
            Some(&branch),
            Some(&search),
        )
    }

    /// Re-fetch the session list with the picker's current filters (keeps the picker).
    pub(super) fn request_sessions(&mut self, serve: &mut Serve, offset: usize, more: bool) {
        let args = self.sessions_args_for(offset);
        let id = serve.command("sessions", args);
        self.pending
            .push((id, if more { Pending::SessionsMore } else { Pending::Sessions }));
    }

    /// Remember the id → alias pairs in a `sessions` reply for pickers and completion.
    pub(super) fn remember_session_aliases(&mut self, d: &Value) {
        for s in d["sessions"].as_array().into_iter().flatten() {
            if let (Some(id), Some(alias)) = (
                s["id"].as_str(),
                s["alias"].as_str().filter(|a| !a.is_empty()),
            ) {
                self.session_aliases.insert(id.to_string(), alias.to_string());
            }
        }
    }

    /// What a session reference prefills/inserts: the alias when one is known, else `fallback`.
    pub(super) fn session_ref<'a>(&self, id: &'a str, fallback: &'a str) -> String {
        self.session_aliases
            .get(id)
            .cloned()
            .unwrap_or_else(|| fallback.to_string())
    }

    /// a user-driven switch (/resume, picker, /new, /fork): remember where we came from
    pub(super) fn switch_session(&mut self, target: Option<String>) {
        let cur = self.session_full.clone();
        let same = target
            .as_deref()
            .is_some_and(|t| !t.is_empty() && cur.starts_with(t));
        if !cur.is_empty() && !same {
            self.nav_back.push(cur);
            self.nav_forward.clear();
        }
        self.respawn_into(target);
    }

    /// /back and /forward: move one step through the session history
    pub(super) fn navigate(&mut self, forward: bool) {
        let (from, to) = if forward {
            (&mut self.nav_forward, &mut self.nav_back)
        } else {
            (&mut self.nav_back, &mut self.nav_forward)
        };
        let Some(id) = from.pop() else {
            let msg = if forward {
                t("没有可前进的会话", "No session to go forward to")
            } else {
                t("没有可返回的会话", "No session to go back to")
            };
            self.push(msg, Tone::Muted);
            return;
        };
        if !self.session_full.is_empty() {
            to.push(self.session_full.clone());
        }
        let arrow = if forward { "→" } else { "←" };
        let short = short_session(&id).to_string();
        self.push(
            tr!("{arrow} 切换到会话 {short} …" | "{arrow} switching to session {short} …"),
            Tone::Muted,
        );
        self.respawn_into(Some(id));
    }

    /// switching context means a new serve child; wipe the old transcript and turn state
    pub(super) fn respawn_into(&mut self, target: Option<String>) {
        let keep: Vec<ChatLine> = self.lines.drain(..).last().into_iter().collect();
        self.lines = keep; // the "resuming…/new session" notice just pushed
        // The next serve can reuse task ids, starting at t1.
        self.task_logs.clear();
        self.background_progress.clear();
        self.task_log_open.clear();
        self.task_log_expanded_keys.clear();
        self.task_log_areas.clear();
        self.turn_secs.clear();
        self.folded_turns.clear();
        self.open_runs.clear();
        self.open_turn = None;
        self.closed_runs.clear();
        self.stream.clear();
        self.thinking.clear();
        self.pending.clear();
        self.btw_id = None;
        self.btw_title = None;
        self.permission = None;
        self.secret = None;
        self.ime_restore_prev();
        self.viewer = None;
        self.pending_viewer = None;
        self.edited = None;
        self.nvim_request = None;
        // image chip ids are per-session: stale ids must not reopen another session's files
        self.images.clear();
        self.next_image = 1;
        self.busy = false;
        self.last_tps = None;
        self.turn_started = None; // the old session's timer must not read as a running turn
        self.deferred.clear(); // kept slash commands belonged to the session left behind
        self.cost = 0.0;
        self.cost_cny = None;
        self.cost_priced = true;
        self.turn_cost_usd = 0.0;
        self.turn_cost_cny = None;
        self.context_tokens = 0;
        self.context_window = 0;
        self.scroll_back = 0;
        self.last_visual_total = 0;
        self.unread_rows = 0;
        self.jump_area = Rect::default();
        // problems belong to the session that edited the files
        self.problems.clear();
        self.problems_sel = 0;
        self.problems_manage = false;
        self.problems_rows.clear();
        self.respawn = Some(target);
    }

    /// Send /handoff (`HandoffTarget`) or /takeover (`TakeoverSource`) for `session`.
    pub(super) fn send_transfer(
        &mut self,
        purpose: PickerKind,
        session: &str,
        note: &str,
        full: bool,
        run: bool,
        serve: &mut Serve,
    ) {
        let full = full && purpose == PickerKind::HandoffTarget;
        let run = run && purpose == PickerKind::HandoffTarget;
        let (cmd, pending, msg) = if full {
            (
                "handoff",
                Pending::Handoff,
                t("⇢ 正在复制完整对话记录…", "⇢ Copying the full transcript…"),
            )
        } else if purpose == PickerKind::HandoffTarget {
            (
                "handoff",
                Pending::Handoff,
                t("⇢ 正在生成进展摘要…", "⇢ Writing the brief…"),
            )
        } else {
            (
                "takeover",
                Pending::Takeover,
                t(
                    "⇠ 正在读取并总结该会话…",
                    "⇠ Reading and summarizing that session…",
                ),
            )
        };
        let mut extra = vec![("session", Value::String(session.to_string()))];
        if !note.is_empty() {
            extra.push(("note", Value::String(note.to_string())));
        }
        if full {
            extra.push(("full", Value::Bool(true)));
        }
        if run {
            extra.push(("run", Value::Bool(true)));
        }
        let id = serve.command(cmd, extra);
        self.pending.push((id, pending));
        self.push(msg, Tone::Muted);
    }
}
