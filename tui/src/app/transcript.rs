use super::*;

impl App {
    /// the chat exactly as drawn — scroll math and mouse hit testing use the same lines
    /// A `⚙ …` row is a tool call. Its result rewrites that row; a failure or an interrupt
    /// turns it warning-toned, so both tones count.
    pub(super) fn is_tool_line(line: &ChatLine) -> bool {
        line.text.starts_with("⚙ ") && matches!(line.tone, Tone::Muted | Tone::Warning)
    }

    pub(super) fn jump_to_bottom(&mut self) {
        self.scroll_back = 0;
        self.unread_rows = 0;
    }

    pub(super) fn scroll_chat_down(&mut self, rows: usize) {
        self.scroll_back = self.scroll_back.saturating_sub(rows);
        if self.scroll_back == 0 {
            self.unread_rows = 0;
        }
    }
    /// The source index of the newest user prompt: the turn it started is the current one.
    pub(super) fn last_prompt(&self) -> Option<usize> {
        self.lines.iter().rposition(|l| l.tone == Tone::User)
    }

    /// A user line's first row reads `❯ …`; the prompt header shows the text without it.
    /// `None` for a collapsed long prompt — its first row is the fold notice
    /// (`❯ [粘贴 …]` / `❯ [Pasted …]`), and naming the paste would say nothing.
    pub(super) fn prompt_header_text(text: &str) -> Option<String> {
        let first = text.lines().next()?.trim_start().strip_prefix("❯ ")?;
        let first = first.trim();
        if first.starts_with('[') {
            return None;
        }
        Some(first.to_string())
    }

    /// A prompt that merely urges continuation ("continue", "继续", "go on", "go", "do it",
    /// "y", "yes", "ok", …) — what a user types after a dropped connection. The prompt
    /// header skips these so it names the last prompt with real content instead.
    pub(super) fn is_filler_prompt(text: &str) -> bool {
        let tight: String = text
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .trim_end_matches(['!', '。', '！', '.', '~', '～'])
            .to_lowercase();
        [
            "continue",
            "goon",
            "goto",
            "resume",
            "proceed",
            "carryon",
            "go",
            "doit",
            "y",
            "yes",
            "ok",
            "k",
            "继续",
            "接着继续",
            "接着来",
            "接着做",
            "接着干",
            "继续吧",
            "继续执行",
            "继续进行",
            "继续干活",
            "往下做",
            "往下继续",
            "接着往下做",
            "接着说",
            "继续说",
        ]
        .iter()
        .any(|w| tight == *w)
    }

    /// The running turn is over: remember how long it took, under its prompt's line.
    pub(super) fn turn_finished(&mut self) {
        if let (Some(t0), Some(u)) = (self.turn_started, self.last_prompt()) {
            self.turn_secs.insert(u, t0.elapsed().as_secs());
        }
    }

    /// The chat in three fold levels, the way Grok's transcript does it. A *turn* is
    /// everything after its user prompt up to the next one; its reply gets a `Worked for`
    /// header row. Within the reply a *run* — the tool calls with the thinking between
    /// them, from the stretch's first line to its last finished call, no message text in
    /// between — folds into one summary row once it holds more than one line. The header
    /// folds the whole reply to that one row (level 1); the summary opens the run's rows
    /// again (level 3). A call still in flight and thinking after the last call keep their
    /// own rows, whatever the fold, so the live turn stays readable.
    pub(super) fn fold_plan(&self) -> Vec<Slot> {
        let mut plan = Vec::new();
        let mut turn: Option<usize> = None;
        let mut headed = false; // the current turn's header row is out
        let mut skipping = false; // the current turn is folded: its reply shows nothing
        let mut seg: Vec<usize> = Vec::new(); // tool and thinking lines of a possible run
        for i in 0..self.lines.len() {
            let line = &self.lines[i];
            if line.tone == Tone::User {
                self.flush_run(&mut seg, turn, &mut headed, &mut plan);
                turn = Some(i);
                headed = false;
                skipping = false;
                plan.push(Slot::Line(i));
                // level 1: the header row stands for the whole reply
                if self.folded_turns.contains(&i) && self.turn_timed(i) {
                    plan.push(Slot::Header(i));
                    headed = true;
                    skipping = true;
                }
                continue;
            }
            if skipping {
                continue;
            }
            if turn.is_some() && (Self::is_tool_line(line) || line.tone == Tone::Thinking) {
                seg.push(i);
                continue;
            }
            self.flush_run(&mut seg, turn, &mut headed, &mut plan);
            self.place_header(turn, &mut headed, &mut plan);
            plan.push(Slot::Line(i));
        }
        self.flush_run(&mut seg, turn, &mut headed, &mut plan);
        plan
    }

    /// A stretch of tool and thinking lines ends here: fold what folds, row what rows.
    pub(super) fn flush_run(
        &self,
        seg: &mut Vec<usize>,
        turn: Option<usize>,
        headed: &mut bool,
        plan: &mut Vec<Slot>,
    ) {
        if seg.is_empty() {
            return;
        }
        self.place_header(turn, headed, plan);
        // the run ends at the last call that already has its result
        let foldable = seg
            .iter()
            .rposition(|&i| Self::is_tool_line(&self.lines[i]) && self.lines[i].tool_id.is_none())
            .map_or(0, |k| k + 1);
        // the summary row leads the run either way: `✓` over folded rows, `⌄` over open ones
        if foldable >= 2 {
            plan.push(Slot::Summary(seg[0], seg[foldable - 1]));
            if !self.run_open(seg[0], turn) {
                seg.drain(..foldable);
            }
            plan.extend(seg.drain(..).map(Slot::Line));
        } else {
            // a lone call with nothing else to fold keeps its own row
            plan.extend(seg.drain(..).map(Slot::Line));
        }
    }

    /// Whether a run shows its rows: the turn the user is watching keeps them open (a
    /// fold while it works would shorten the block above the input and everything above it
    /// would jump down), unless they folded it by hand; every other run follows `open_runs`.
    pub(super) fn run_open(&self, first: usize, turn: Option<usize>) -> bool {
        match turn {
            Some(u) if self.open_turn == Some(u) => !self.closed_runs.contains(&first),
            _ => self.open_runs.contains(&first),
        }
    }

    /// The turn a source line belongs to: the newest user line at or before it.
    pub(super) fn turn_of(&self, i: usize) -> Option<usize> {
        let end = (i + 1).min(self.lines.len());
        self.lines[..end].iter().rposition(|l| l.tone == Tone::User)
    }

    /// A turn whose length is known — running now, or timed when it ended — gets a
    /// header; one restored from history has no time to show and goes without.
    pub(super) fn turn_timed(&self, u: usize) -> bool {
        self.turn_secs.contains_key(&u)
            || (self.busy && self.turn_started.is_some() && self.last_prompt() == Some(u))
    }

    /// A turn's header row and its rule, once per turn, before its first reply row.
    pub(super) fn place_header(&self, turn: Option<usize>, headed: &mut bool, plan: &mut Vec<Slot>) {
        if let Some(u) = turn.filter(|_| !*headed)
            && self.turn_timed(u)
        {
            plan.push(Slot::Header(u));
            plan.push(Slot::Rule);
            *headed = true;
        }
    }

    /// `Worked for 35s ⌄` — `›` while the turn is folded to this row. A turn still
    /// running shows its age so far.
    pub(super) fn header_line(&self, u: usize) -> ChatLine {
        let mark = if self.folded_turns.contains(&u) {
            "›"
        } else {
            "⌄"
        };
        let live = self.busy && self.turn_started.is_some() && self.last_prompt() == Some(u);
        let text = if live {
            tr!(
                "工作中 {} {mark}" | "Working {} {mark}",
                Self::fmt_elapsed(
                    self.turn_started
                        .map(|t| t.elapsed().as_secs())
                        .unwrap_or(0)
                )
            )
        } else {
            tr!(
                "用时 {} {mark}" | "Worked for {} {mark}",
                Self::fmt_elapsed(self.turn_secs.get(&u).copied().unwrap_or(0))
            )
        };
        ChatLine {
            text,
            tone: Tone::Muted,
            links: Vec::new(),
            original_prompt: None,
            ts: None,
            output: None,
            prompt_state: None,
            tool_id: None,
            task_id: None,
            source_index: u,
            notice: false,
            expanded: false,
            call: None,
            frame: None,
            wordmark: false,
            fold: Some(FoldRow::Turn),
        }
    }

    /// The rule under a turn header, the chat's width.
    pub(super) fn header_rule_row(&self) -> ChatLine {
        let width = if self.chat_inner_w > 0 {
            self.chat_inner_w as usize
        } else {
            40
        };
        ChatLine {
            text: "─".repeat(width.saturating_sub(2).max(10)),
            tone: Tone::Muted,
            links: Vec::new(),
            original_prompt: None,
            ts: None,
            output: None,
            prompt_state: None,
            tool_id: None,
            task_id: None,
            source_index: usize::MAX,
            notice: false,
            expanded: false,
            call: None,
            frame: None,
            wordmark: false,
            fold: None,
        }
    }

    /// One count of a run summary in the interface's language; the English text takes a
    /// plural `s` (`Used 1 tool` / `Used 2 tools`).
    pub(super) fn count_text(n: usize, zh: String, en_singular: String, en_plural: String) -> String {
        if crate::lang::is_zh() {
            zh
        } else if n == 1 {
            en_singular
        } else {
            en_plural
        }
    }

    /// `🔧 Used 1 tool, searched 1 time, and ran 3 commands ✓` — ✓ when every call in the
    /// run succeeded, ✗ otherwise, ⌄ once the run is open.
    pub(super) fn summary_line(&self, first: usize, last: usize) -> ChatLine {
        let (mut tools, mut searches, mut commands, mut failed) = (0usize, 0usize, 0usize, false);
        for line in &self.lines[first..=last] {
            if !Self::is_tool_line(line) {
                continue;
            }
            match line.text["⚙ ".len()..].split(' ').next().unwrap_or("") {
                "bash" => commands += 1,
                "web_search" => searches += 1,
                _ => tools += 1,
            }
            failed |= line.tone == Tone::Warning;
        }
        let mut parts: Vec<String> = Vec::new();
        if tools > 0 {
            parts.push(Self::count_text(
                tools,
                format!("使用 {tools} 个工具"),
                format!("Used {tools} tool"),
                format!("Used {tools} tools"),
            ));
        }
        if searches > 0 {
            parts.push(Self::count_text(
                searches,
                format!("搜索 {searches} 次"),
                format!("searched {searches} time"),
                format!("searched {searches} times"),
            ));
        }
        if commands > 0 {
            parts.push(Self::count_text(
                commands,
                format!("运行 {commands} 条命令"),
                format!("ran {commands} command"),
                format!("ran {commands} commands"),
            ));
        }
        let mut text = if crate::lang::is_zh() {
            parts.join("，")
        } else {
            match parts.len() {
                0 => String::new(),
                1 => {
                    let only = parts.pop().unwrap_or_default();
                    let mut chars: Vec<char> = only.chars().collect();
                    if let Some(c) = chars.first_mut() {
                        c.make_ascii_uppercase();
                    }
                    chars.into_iter().collect()
                }
                2 => parts.join(" and "),
                _ => {
                    let last_part = parts.pop().unwrap_or_default();
                    format!("{}, and {last_part}", parts.join(", "))
                }
            }
        };
        let mark = if self.run_open(first, self.turn_of(first)) {
            "⌄"
        } else if failed {
            "✗"
        } else {
            "✓"
        };
        text = format!("🔧 {text} {mark}");
        if self.ascii {
            text = asciify(&text);
        }
        ChatLine {
            text,
            tone: Tone::Muted,
            links: Vec::new(),
            original_prompt: None,
            ts: None,
            output: None,
            prompt_state: None,
            tool_id: None,
            task_id: None,
            source_index: first,
            notice: false,
            expanded: false,
            call: None,
            frame: None,
            wordmark: false,
            fold: Some(FoldRow::Run),
        }
    }

    /// Alt+F: the newest turn folds to its `Worked for` row, or opens again.
    pub(super) fn toggle_turn_fold(&mut self) {
        if let Some(u) = self
            .last_prompt()
            .filter(|&u| u + 1 < self.lines.len() && self.turn_timed(u))
            && !self.folded_turns.insert(u)
        {
            self.folded_turns.remove(&u);
        }
    }

    /// Alt+G: the newest run — the last summary row, or the last run opened — toggles
    /// between its summary row and its rows.
    pub(super) fn toggle_last_run(&mut self) {
        let newest_folded = self.fold_plan().into_iter().rev().find_map(|s| {
            if let Slot::Summary(first, _) = s {
                Some(first)
            } else {
                None
            }
        });
        let target = newest_folded.max(self.open_runs.iter().copied().max());
        if let Some(first) = target {
            self.toggle_run(first);
        }
    }

    /// Fold or open one run by hand: the watched turn's runs are open unless closed, so
    /// they toggle `closed_runs`; every other run toggles `open_runs`.
    pub(super) fn toggle_run(&mut self, first: usize) {
        let watched = self.open_turn.is_some() && self.open_turn == self.turn_of(first);
        let set = if watched {
            &mut self.closed_runs
        } else {
            &mut self.open_runs
        };
        if !set.insert(first) {
            set.remove(&first);
        }
    }

    /// The width a task-log panel's content wraps to (the chat width less the frame).
    pub(super) fn task_log_content_width(&self) -> usize {
        let chat_w = if self.chat_inner_w > 0 {
            self.chat_inner_w as usize
        } else {
            80
        };
        chat_w.saturating_sub(4).max(8)
    }

    /// Append one entry to a task's inline log (created on first sight). Repeated identical
    /// frames collapse; while the panel is scrolled up, `scroll_up` grows by the lines the
    /// new entry adds so the paused view stays on the same content.
    pub(super) fn push_task_log(&mut self, key: &str, agent: String, entry: TaskLogEntry) {
        let width = self.task_log_content_width();
        if let Some(log) = self.task_logs.get_mut(key) {
            if log.agent.is_empty() {
                log.agent = agent;
            }
            if log.entries.iter().rev().take(4).any(|e| e.same(&entry)) {
                return;
            }
            if log.scroll_up > 0 {
                log.scroll_up += Self::task_log_entry_rows(&entry, width, self.ascii).len();
            }
            log.entries.push(entry);
        } else {
            let mut log = TaskLog {
                agent,
                ..Default::default()
            };
            log.entries.push(entry);
            self.task_logs.insert(key.to_string(), log);
        }
    }

    /// One log entry rendered to (text, tone) lines at `width`. The panel viewport, rather
    /// than an entry-level line cap, controls how much is visible at once.
    /// `text` has already been through [`clean_task_log_text`].
    pub(super) fn task_log_entry_rows(entry: &TaskLogEntry, width: usize, ascii: bool) -> Vec<(String, Tone)> {
        let w = width.max(4);
        let (glyph, tone, body) = match entry.kind {
            TaskLogKind::Start => {
                let start = tr!("启动" | "starting");
                let body = if entry.text.is_empty() {
                    start
                } else {
                    format!("{start} · {}", entry.text)
                };
                ("▶ ", Tone::Muted, body)
            }
            TaskLogKind::Step => {
                let sep = if entry.tool.is_empty() { "" } else { " " };
                (
                    "▸ ",
                    Tone::Text,
                    format!("{}{sep}{}", entry.tool, entry.text),
                )
            }
            TaskLogKind::Output => ("  │ ", Tone::Muted, entry.text.clone()),
            TaskLogKind::Text => ("✎ ", Tone::Subagent, entry.text.clone()),
            TaskLogKind::Model => ("↻ ", Tone::Muted, entry.text.clone()),
        };
        let prefix = if ascii {
            match entry.kind {
                TaskLogKind::Start | TaskLogKind::Step | TaskLogKind::Text => "> ",
                TaskLogKind::Output => "  | ",
                TaskLogKind::Model => "~ ",
            }
        } else {
            glyph
        };
        let pw = display_width(prefix);
        let body_w = w.saturating_sub(pw).max(4);
        let cont = " ".repeat(pw);
        let mut out: Vec<(String, Tone)> = Vec::new();
        for (i, line) in body.split('\n').enumerate() {
            let wrapped: Vec<String> = wrap_chat_rows(&[line.to_string()], body_w)
                .into_iter()
                .map(|r| r.text)
                .collect();
            let wrapped = if wrapped.is_empty() {
                vec![String::new()]
            } else {
                wrapped
            };
            for (j, piece) in wrapped.into_iter().enumerate() {
                let lead = if i == 0 && j == 0 {
                    prefix
                } else {
                    cont.as_str()
                };
                out.push((format!("{lead}{piece}"), tone));
            }
        }
        out
    }

    /// The inline log window drawn under a task's ⚙ row: a framed slice of its log,
    /// tail-following unless the wheel scrolled it up. Clamps the stored scroll to what
    /// was drawn and returns the rows to splice into the chat.
    pub(super) fn task_log_panel_rows(
        &mut self,
        key: &str,
        li: usize,
        width: usize,
        window: usize,
    ) -> Vec<ChatRow> {
        let w = width.max(1);
        let cw = w.saturating_sub(4).max(4);
        let ascii = self.ascii;
        let (agent, mut lines, steps, outputs) = {
            let Some(log) = self.task_logs.get(key) else {
                return Vec::new();
            };
            let mut out: Vec<(String, Tone)> = Vec::new();
            for e in &log.entries {
                out.extend(Self::task_log_entry_rows(e, cw, ascii));
            }
            let steps = log
                .entries
                .iter()
                .filter(|e| e.kind == TaskLogKind::Step)
                .count();
            let outputs = log
                .entries
                .iter()
                .filter(|e| e.kind == TaskLogKind::Output)
                .count();
            (log.agent.clone(), out, steps, outputs)
        };
        if lines.is_empty() {
            lines.push((
                t("（还没有子任务活动）", "(no sub-agent activity yet)").to_string(),
                Tone::Muted,
            ));
        }
        let window = window.max(1);
        let max_scroll = lines.len().saturating_sub(window);
        let sc = if let Some(log) = self.task_logs.get_mut(key) {
            log.max_scroll = max_scroll;
            log.scroll_up = log.scroll_up.min(max_scroll);
            log.scroll_up
        } else {
            0
        };
        let end = lines.len() - sc;
        let start = end.saturating_sub(window);
        let body: Vec<(String, Tone)> = lines[start..end].to_vec();
        let follow = if sc == 0 {
            t("跟随末尾", "following").to_string()
        } else {
            tr!("上滚 {sc} 行 · 已暂停" | "{sc} lines up · paused")
        };
        let title = tr!(" ⚙ {agent} · {steps} 步 · {outputs} 输出 · {follow} "
            | " ⚙ {agent} · {steps} steps · {outputs} outputs · {follow} ");
        let mut rows: Vec<ChatRow> = Vec::new();
        let row = |text: String, tone: Tone| ChatRow {
            line: li,
            cs: 0,
            ce: 0,
            text,
            x: 0,
            user: false,
            think: false,
            border: false,
            wordmark: false,
            panel: Some(tone),
            panel_button: false,
        };
        if w < 8 {
            for (text, tone) in body {
                rows.push(row(clip_to_width(text.trim_end(), w), tone));
            }
            return rows;
        }
        let (tl, bl, br, hz, vl) = if ascii {
            ("+", "+", "+", "-", "|")
        } else {
            ("╭", "╰", "╯", "─", "│")
        };
        let fill = w.saturating_sub(2);
        // The frame's top-right corner cell is the button: ⤢ grows the window, ⤡ folds it
        // back to the strip. The title stops short of it, so a long title never meets it.
        let (btn, title_w) = if self.task_log_expanded(key) {
            ("⤡", fill.saturating_sub(1))
        } else {
            ("⤢", fill.saturating_sub(2))
        };
        let head = clip_to_width(&format!("{hz}{title}"), title_w);
        let rest = title_w.saturating_sub(display_width(&head));
        let mut head_row = row(format!("{tl}{head}{}{hz}", hz.repeat(rest)), Tone::Muted);
        head_row.text = clip_to_width(&format!("{}{btn}", head_row.text), w);
        head_row.panel_button = true;
        rows.push(head_row);
        for (text, tone) in body {
            let inner = clip_to_width(text.trim_end(), cw);
            rows.push(row(format!("{vl} {inner} {vl}"), tone));
        }
        rows.push(row(format!("{bl}{}{br}", hz.repeat(fill)), Tone::Muted));
        rows
    }

    /// Whether a task's inline log window is grown past its default strip.
    pub(super) fn task_log_expanded(&self, key: &str) -> bool {
        self.task_log_expanded_keys.iter().any(|k| k == key)
    }

    /// The expand button of one task's window: grow it to what the terminal can spare, or
    /// fold it back to the strip. The window keeps its own scroll position either way —
    /// the paused view must not jump when the frame grows under it.
    pub(super) fn toggle_task_log_expand(&mut self, key: &str) {
        if let Some(pos) = self.task_log_expanded_keys.iter().position(|k| k == key) {
            self.task_log_expanded_keys.remove(pos);
            return;
        }
        self.task_log_expanded_keys.push(key.to_string());
    }

    /// The task key whose log-window expand button (the frame's top-right cell) sits under
    /// a terminal position, if any. The button is the corner cell of the panel's top row,
    /// so the click has to land in the last two columns of the chat's right edge.
    pub(super) fn task_log_button_at(&self, row: u16, column: u16, chat_y: u16) -> Option<String> {
        let g = self.global_row(row, chat_y)?;
        let r = self.chat_rows.get(g)?;
        if !r.panel_button {
            return None;
        }
        // the corner glyph is the final column; the cell before it belongs to the button too
        let right = self.chat_area.x + self.chat_area.width.saturating_sub(2);
        if column >= right {
            self.task_log_key_of_panel_row(g)
        } else {
            None
        }
    }

    /// The task key of the ⚙ line a drawn panel row belongs to: panel rows carry their
    /// task line's index, and that line holds the key.
    pub(super) fn task_log_key_of_panel_row(&self, g: usize) -> Option<String> {
        let li = self.chat_rows.get(g)?.line;
        self.chat_lines().get(li)?.task_id.clone()
    }

    /// The task key of the ⚙ row under a terminal position (if it is a sub-agent task row).
    pub(super) fn task_row_key_at(&self, row: u16, chat_y: u16) -> Option<String> {
        let g = self.global_row(row, chat_y)?;
        let r = self.chat_rows.get(g)?;
        if r.panel.is_some() || r.wordmark || r.border || r.user {
            return None;
        }
        self.chat_lines()
            .get(r.line)
            .and_then(|l| l.task_id.clone())
    }

    /// Open or fold one task's inline log window; opening starts at the tail.
    pub(super) fn toggle_task_log(&mut self, key: &str) {
        if let Some(pos) = self.task_log_open.iter().position(|k| k == key) {
            self.task_log_open.remove(pos);
            self.task_log_expanded_keys.retain(|k| k != key);
            return;
        }
        self.task_log_open.push(key.to_string());
        if let Some(log) = self.task_logs.get_mut(key) {
            log.scroll_up = 0;
        }
    }

    /// The open log panel under a terminal position, if the pointer is over one.
    pub(super) fn task_log_area_at(&self, pos: Position) -> Option<String> {
        self.task_log_areas
            .iter()
            .find(|(_, r)| r.contains(pos))
            .map(|(k, _)| k.clone())
    }

    /// Wheel over a log panel: up pauses tail-following, down back to the bottom resumes it.
    pub(super) fn scroll_task_log(&mut self, key: &str, up: bool) {
        if let Some(log) = self.task_logs.get_mut(key) {
            if up {
                log.scroll_up = (log.scroll_up + 3).min(log.max_scroll);
            } else {
                log.scroll_up = log.scroll_up.saturating_sub(3);
            }
        }
    }

    pub(super) fn chat_lines(&self) -> Vec<ChatLine> {
        self.chat_lines_mode(true)
    }

    /// The chat's rows. `fold` places each turn's header and folds a run of tool calls
    /// into its summary row (fold_plan); without it every source line is its own row —
    /// the transcript's view, where nothing is hidden.
    pub(super) fn chat_lines_mode(&self, fold: bool) -> Vec<ChatLine> {
        let wordmark = self.kept_wordmark();
        // the expand hint is spelled out on the first collapsed long thinking block only
        let first_folded = self.lines.iter().position(|l| {
            l.tone == Tone::Thinking
                && !l.expanded
                && (l.text.lines().count() > THINK_PREVIEW_LINES
                    || l.text.chars().count() > THINK_PREVIEW_CHARS)
        });
        let plan: Vec<Slot> = if fold {
            self.fold_plan()
        } else {
            (0..self.lines.len()).map(Slot::Line).collect()
        };
        let mut lines: Vec<ChatLine> = plan
            .into_iter()
            .filter_map(|slot| {
                let source_index = match slot {
                    Slot::Line(i) => i,
                    Slot::Header(u) => return Some(self.header_line(u)),
                    Slot::Rule => return Some(self.header_rule_row()),
                    // focus hides tool activity; the turn's header above it stays
                    Slot::Summary(first, last) => {
                        return if self.focus {
                            None
                        } else {
                            Some(self.summary_line(first, last))
                        };
                    }
                };
                let line = &self.lines[source_index];
                if self.focus
                    && (line.tone == Tone::Thinking
                        || (line.tone == Tone::Muted && line.text.starts_with("⚙ ")))
                {
                    return None;
                }
                let mut text = if line.tone == Tone::Thinking {
                    thinking_view(
                        &line.text,
                        line.expanded,
                        first_folded == Some(source_index),
                    )
                } else if let (Some(call), Some((head, tail))) = (&line.call, &line.frame) {
                    // one row, whatever the width: the call gets what head, tail and
                    // the optional [HH:MM] leave (1 spare column for … under /ascii)
                    let width = if self.chat_inner_w > 0 {
                        self.chat_inner_w as usize
                    } else {
                        BRIEF_CHARS + display_width(head) + display_width(tail)
                    };
                    let ts = if self.timestamps { 8 } else { 0 };
                    let avail =
                        width.saturating_sub(display_width(head) + display_width(tail) + ts + 1);
                    let brief = format!("{head}{}{tail}", fit_call(call, avail));
                    if line.notice {
                        // Even the line count and shortcut may not fit a narrow pane.
                        fit_call(&brief, width.saturating_sub(ts + 1))
                    } else {
                        brief
                    }
                } else {
                    line.text.clone()
                };
                // density 2 previews every call's output inline; 0 and 1 (default) keep each
                // call to its one line, failures too: their output is a double-click away
                let show_output = self.density >= 2;
                if show_output && let Some(output) = &line.output {
                    let preview = output
                        .lines()
                        .filter(|line| !line.trim().is_empty())
                        .take(if self.density >= 2 { 30 } else { 8 })
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !preview.is_empty() {
                        text.push('\n');
                        text.push_str(
                            &preview
                                .lines()
                                .map(|line| format!("  {line}"))
                                .collect::<Vec<_>>()
                                .join("\n"),
                        );
                    }
                }
                if self.ascii {
                    if line.tone == Tone::Thinking
                        && let Some(rest) = text.strip_prefix(THINK_ICON)
                    {
                        text = format!("{THINK_ICON_ASCII}{rest}");
                    }
                    text = asciify(&text);
                }
                if self.timestamps
                    && let Some(ts) = &line.ts
                    && !text.starts_with('[')
                {
                    text = format!("{ts} {text}");
                }
                Some(ChatLine {
                    text,
                    tone: line.tone,
                    links: line.links.clone(),
                    original_prompt: line.original_prompt.clone(),
                    ts: line.ts.clone(),
                    output: line.output.clone(),
                    prompt_state: line.prompt_state,
                    tool_id: line.tool_id.clone(),
                    task_id: line.task_id.clone(),
                    source_index,
                    notice: line.notice,
                    expanded: line.expanded,
                    call: line.call.clone(),
                    frame: line.frame.clone(),
                    wordmark: false,
                    fold: None,
                })
            })
            .collect();
        // a run summary with nothing under it yet (the turn is still working on it) gets one
        // empty row below, so it does not sit flush on the input; text after it replaces the gap
        if lines.last().is_some_and(|l| l.fold == Some(FoldRow::Run)) {
            let mut gap = self.header_rule_row();
            gap.text = String::new();
            lines.push(gap);
        }
        // the wordmark leads the chat
        if let Some(text) = wordmark {
            lines.insert(
                0,
                ChatLine {
                    text,
                    tone: Tone::Text,
                    links: Vec::new(),
                    original_prompt: None,
                    ts: None,
                    output: None,
                    prompt_state: None,
                    tool_id: None,
                    task_id: None,
                    source_index: usize::MAX,
                    notice: false,
                    expanded: false,
                    call: None,
                    frame: None,
                    wordmark: true,
                    fold: None,
                },
            );
        }
        lines
    }

    /// The newest user prompt whose first row is above the view (global row `offset`),
    /// and the scroll_back that puts that row just under the header row. Bare "continue"-class
    /// prompts don't count: when one carries the view, the prompt the user actually wants to
    /// read is the last substantive one further up.
    pub(super) fn prompt_above(
        &self,
        offset: usize,
        tones: &[Tone],
        chat_h: usize,
    ) -> Option<(String, usize)> {
        let mut found: Option<(usize, usize)> = None; // (line, first row)
        let mut prev_line = usize::MAX;
        for (g, row) in self.chat_rows.iter().enumerate().take(offset) {
            if row.line != prev_line {
                prev_line = row.line;
                if tones.get(row.line) == Some(&Tone::User) {
                    let Some(text) = self
                        .chat_lines()
                        .get(row.line)
                        .and_then(|l| Self::prompt_header_text(&l.text))
                    else {
                        continue; // a collapsed paste: nothing to name
                    };
                    if Self::is_filler_prompt(&text) && found.is_some() {
                        continue; // keep walking: an older substantive prompt wins
                    }
                    found = Some((row.line, g));
                    if Self::is_filler_prompt(&text) {
                        // the newest prompt is filler and it's all there is: stop here,
                        // the view is at the bottom and this prompt is what the user
                        // just typed — an older one further up is not what they want
                        break;
                    }
                }
            }
        }
        let (line, first) = found?;
        let text = Self::prompt_header_text(&self.chat_lines().get(line)?.text)?;
        let total = self.chat_rows.len();
        // the header covers the top row, so land the prompt's first row on row 1
        let back = total
            .saturating_sub(chat_h + first.saturating_sub(1))
            .max(1);
        Some((text, back))
    }

    /// alt+↑/alt+↓ hop between user prompts. Backward reuses prompt_above —
    /// the prompt's first row lands right under the header row; forward lands
    /// the next prompt starting below the view the same way, and past the
    /// newest one it returns to the bottom (and clears the unread counter).
    pub(super) fn jump_prompt(&mut self, next: bool) {
        let chat_h = self.chat_area.height as usize;
        if chat_h == 0 || self.chat_rows.is_empty() {
            return;
        }
        let total = self.chat_rows.len();
        let offset = total.saturating_sub(chat_h + self.scroll_back);
        if !next {
            if let Some((_, back)) = self.prompt_above(offset, &self.tone_rows(), chat_h) {
                self.scroll_back = back;
            }
            return;
        }
        let tones = self.tone_rows();
        let mut prev_line = usize::MAX;
        let target = self.chat_rows.iter().enumerate().find_map(|(g, row)| {
            if row.line != prev_line {
                prev_line = row.line;
                if tones.get(row.line) == Some(&Tone::User) && g >= offset + chat_h {
                    return Some(g);
                }
            }
            None
        });
        match target {
            Some(first) => {
                self.scroll_back = total
                    .saturating_sub(chat_h + first.saturating_sub(1))
                    .max(1);
            }
            None => self.jump_to_bottom(),
        }
    }

    /// per chat-line tones for row-walking helpers
    pub(super) fn tone_rows(&self) -> Vec<Tone> {
        self.chat_lines().iter().map(|l| l.tone).collect()
    }

    /// While following the bottom (scroll_back = 0): the newest prompt the view has
    /// scrolled past — its first row is above the visible window — and the scroll_back
    /// that puts it just under the header row. `None` while the prompt is still on
    /// screen: the header would be noise over a prompt the user can already read.
    pub(super) fn newest_prompt_out_of_sight(&self, chat_h: usize) -> Option<(usize, usize)> {
        if chat_h == 0 || self.scroll_back > 0 {
            return None;
        }
        let total = self.chat_rows.len();
        let offset = total.saturating_sub(chat_h);
        let tones = self.tone_rows();
        // the newest prompt whose first row sits at or above the view's top; a bare
        // "继续" doesn't hide the substantive prompt below it — the header names the
        // last one with real content, the same rule prompt_above follows
        let mut found: Option<(usize, usize)> = None;
        let mut prev_line = usize::MAX;
        for (g, row) in self.chat_rows.iter().enumerate().take(offset) {
            if row.line != prev_line {
                prev_line = row.line;
                if tones.get(row.line) == Some(&Tone::User) {
                    let Some(text) = self
                        .chat_lines()
                        .get(row.line)
                        .and_then(|l| Self::prompt_header_text(&l.text))
                    else {
                        continue; // a collapsed paste: nothing to name
                    };
                    if Self::is_filler_prompt(&text) && found.is_some() {
                        continue;
                    }
                    found = Some((row.line, g));
                }
            }
        }
        let (line, first) = found?;
        let back = total.saturating_sub(chat_h + first.saturating_sub(1)).max(1);
        Some((line, back))
    }
}
