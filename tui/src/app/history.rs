use super::*;

impl App {
    pub(super) fn load_history(&mut self, d: &Value) {
        let items = match d["items"].as_array() {
            Some(a) if !a.is_empty() => a,
            _ => return,
        };
        let total = d["total"].as_u64().unwrap_or(0) as usize;
        let mut lines = std::mem::take(&mut self.lines);
        let hello = match lines.last() {
            // the banner stays the newest line
            Some(l) if l.text.starts_with("tango serve") => lines.pop(),
            _ => None,
        };
        if total > items.len() {
            self.push(
                tr!(
                    "… 另有 {} 条未显示" | "… {} earlier items not shown",
                    total - items.len()
                ),
                Tone::Muted,
            );
        }
        // replayed ?choice / ?suggest blocks re-arm the panel and todo like live ones;
        // any later user message answered them, so only those after the last one survive.
        // A real choice block is paired with that answer into a read-only reference card.
        let todos_before = self.todos.len();
        let mut pending_choice: Option<Choices> = None;
        for it in items {
            let text = it["text"].as_str().unwrap_or("");
            match it["kind"].as_str() {
                Some("user") => {
                    let panel = pending_choice.take().filter(|c| {
                        !c.quick && !c.predicted && c.suggest.is_none()
                    });
                    self.choices = None;
                    self.todos.truncate(todos_before);
                    // a preset prompt replays as its label: the text went to the model,
                    // the label is what the chat showed when it was sent
                    let shown = it["display"].as_str().unwrap_or(text);
                    if let Some(c) = &panel {
                        self.push_choice_reference(c, shown);
                    }
                    self.push_user(shown);
                    let user_line = self.lines.len().saturating_sub(1);
                    // backfill the ↑/↓ input-box history so recall works right
                    // after resume too (same dedup rule as a live send)
                    if self.prompt_history.last().map(String::as_str) != Some(text) {
                        self.prompt_history.push(text.to_string());
                    }
                    if let Some(line) = self.lines.get_mut(user_line) {
                        line.prompt_state = Some(PromptState::Completed);
                    }
                }
                // a /subagent write-back keeps its own color when the session is resumed
                Some("assistant") if text.starts_with("⑂ subagent ") => {
                    self.push(text, Tone::Subagent);
                }
                Some("assistant") => {
                    // an old text block may keep inline think tags: split them out the same way
                    // the live stream fold does, so the reasoning shows collapsed and never as
                    // literal `<thinking>` text
                    let (thinking, answer) = tango_core::thinktag::split_text(text);
                    self.thinking = thinking;
                    self.stream = answer;
                    self.commit_stream();
                    pending_choice = self.choices.clone().filter(|c| {
                        !c.quick && !c.predicted && c.suggest.is_none()
                    });
                }
                Some("thinking") => {
                    self.thinking = text.to_string();
                    self.commit_stream();
                }
                Some("mail") => {
                    let short: String =
                        short_session(it["from"].as_str().unwrap_or("?")).to_string();
                    self.push(
                        tr!("✉ 来自会话 {short} 的消息：" | "✉ Message from session {short}:"),
                        Tone::Muted,
                    );
                    let (thinking, answer) =
                        tango_core::thinktag::split_text(it["text"].as_str().unwrap_or(""));
                    self.thinking = thinking;
                    self.stream = answer;
                    self.commit_stream();
                }
                Some("handoff") => {
                    let short: String =
                        short_session(it["from"].as_str().unwrap_or("?")).to_string();
                    if it["via"] == "copy" {
                        // a whole transcript: one folded line, double-click opens it
                        let n = text.lines().count();
                        self.push_tool(
                            tr!("⇠ 收到会话 {short} 的完整对话记录（{n} 行 · 双击展开）" | "⇠ Full transcript from session {short} ({n} lines · double-click to expand)"),
                            Tone::Muted,
                            Some(text.to_string()),
                        );
                        continue;
                    }
                    let head = if it["via"] == "takeover" {
                        tr!("⇠ 已接管会话 {short} · 摘要："
                            | "⇠ Took over session {short} · brief:")
                    } else {
                        tr!("⇠ 收到会话 {short} 的进展摘要：" | "⇠ Brief from session {short}:")
                    };
                    self.push(head, Tone::Muted);
                    let (thinking, answer) =
                        tango_core::thinktag::split_text(it["text"].as_str().unwrap_or(""));
                    self.thinking = thinking;
                    self.stream = answer;
                    self.commit_stream();
                }
                Some("tool") => {
                    let name = it["name"].as_str().unwrap_or("?");
                    let ok = !it["isError"].as_bool().unwrap_or(false);
                    let style = if ok { Tone::Muted } else { Tone::Warning };
                    let out = it["output"]
                        .as_str()
                        .map(|s| s.lines().take(200).collect::<Vec<_>>().join("\n"));
                    let (brief, call) = Self::call_brief(&it["input"]);
                    self.push_tool(format!("⚙ {name} {brief}"), style, out);
                    if let Some(line) = self.lines.last_mut() {
                        line.call = Some(call);
                        line.frame = Some((format!("⚙ {name} "), String::new()));
                    }
                }
                _ => {}
            }
        }
        self.push(t("── 已恢复 ──", "── resumed ──"), Tone::Muted);
        let restored = std::mem::take(&mut self.lines);
        lines.extend(restored);
        lines.extend(hello);
        self.lines = lines;
    }

    pub(super) fn open_command_palette(&mut self) {
        let items = slash_pairs()
            .into_iter()
            .map(|(command, description)| PickItem {
                group: String::new(),
                id: command.split(' ').next().unwrap_or(command).into(),
                label: (*command).into(),
                note: (*description).into(),
                warn: false,
                current: false,
            })
            .collect();
        self.picker = Some(Picker::new(PickerKind::Command, items));
    }

    pub(super) fn open_prompt_history(&mut self) {
        if self.prompt_history.is_empty() {
            self.push(t("暂无 prompt 历史", "No prompt history yet"), Tone::Muted);
            return;
        }
        let items = self
            .prompt_history
            .iter()
            .enumerate()
            .rev()
            .map(|(index, text)| PickItem {
                group: String::new(),
                id: index.to_string(),
                label: text.lines().next().unwrap_or("").chars().take(80).collect(),
                note: text.clone(),
                warn: false,
                current: false,
            })
            .collect();
        self.picker = Some(Picker::new(PickerKind::History, items));
    }

    pub(super) fn restore_prompt(&mut self, text: String) {
        let replacement: Vec<char> = text.chars().collect();
        let end = self.input.len();
        self.replace_input_range(0, end, &replacement);
        self.cursor = self.input.len();
        self.popup = None;
    }

    /// (line the cursor sits on, total lines) of the input box
    pub(super) fn cursor_line(&self) -> (usize, usize) {
        let mut current = 0usize;
        let mut total = 1usize;
        for (i, c) in self.input.iter().enumerate() {
            if *c == '\n' {
                total += 1;
                if self.cursor > i {
                    current += 1;
                }
            }
        }
        (current, total)
    }

    /// Show the history entry under `history_nav`, cursor at its end.
    pub(super) fn show_history_entry(&mut self) {
        if let Some(i) = self.history_nav
            && let Some(text) = self.prompt_history.get(i)
        {
            self.restore_prompt(text.clone());
        }
    }

    pub(super) fn take_history_draft(&mut self) -> Option<InputDraft> {
        self.history_nav = None;
        self.history_draft.take()
    }

    pub(super) fn restore_draft(&mut self, draft: Option<InputDraft>) {
        if let Some(d) = draft {
            self.input = d.input;
            self.cursor = d.cursor;
            self.pastes = d.pastes;
            self.popup = None;
        }
    }

    /// Leave history navigation, putting the unsent draft back in the box.
    pub(super) fn exit_history_nav(&mut self) {
        let draft = self.take_history_draft();
        self.restore_draft(draft);
    }

    /// Up in the input box: inside a multi-line entry the cursor climbs a line
    /// first; at the top edge it walks back through sent prompts. Returns false
    /// (key falls through to chat scroll) when there is nothing to recall.
    pub(super) fn history_up(&mut self) -> bool {
        if self.cursor_line().0 > 0 {
            self.move_input_vertical(false);
            return true;
        }
        match self.history_nav {
            None if self.prompt_history.is_empty() => false,
            None => {
                self.history_draft = Some(InputDraft {
                    input: std::mem::take(&mut self.input),
                    cursor: self.cursor,
                    pastes: std::mem::take(&mut self.pastes),
                });
                self.history_nav = Some(self.prompt_history.len() - 1);
                self.show_history_entry();
                true
            }
            Some(0) => true, // already the oldest
            Some(i) => {
                self.history_nav = Some(i - 1);
                self.show_history_entry();
                true
            }
        }
    }

    /// Down is the mirror: last line of a multi-line entry moves the cursor;
    /// past the newest entry the unsent draft comes back to the box.
    pub(super) fn history_down(&mut self) -> bool {
        let (current, total) = self.cursor_line();
        if current + 1 < total {
            self.move_input_vertical(true);
            return true;
        }
        match self.history_nav {
            None => false, // not navigating → let the key scroll the chat
            Some(i) if i + 1 < self.prompt_history.len() => {
                self.history_nav = Some(i + 1);
                self.show_history_entry();
                true
            }
            Some(_) => {
                self.exit_history_nav();
                true
            }
        }
    }

    /// Push the complete composer state onto the session-local stack. Nothing is written to disk.
    pub(super) fn push_current_draft(&mut self) -> bool {
        if self.input.is_empty() {
            return false;
        }
        self.stashed_drafts.push(InputDraft {
            input: std::mem::take(&mut self.input),
            cursor: self.cursor,
            pastes: std::mem::take(&mut self.pastes),
        });
        self.cursor = 0;
        self.popup = None;
        true
    }

    pub(super) fn toggle_draft_stash(&mut self) {
        if self.history_nav.is_some() {
            self.exit_history_nav(); // never stash a recalled entry as the draft
        }
        if self.push_current_draft() {
            let depth = self.stashed_drafts.len();
            self.push(
                tr!(
                    "草稿已暂存（{} 条） · ctrl+s 恢复最近一条"
                        | "Draft stashed ({} in stack) · ctrl+s pops the latest",
                    depth
                ),
                Tone::Muted,
            );
        } else if let Some(draft) = self.stashed_drafts.pop() {
            self.input = draft.input;
            self.cursor = draft.cursor;
            self.pastes = draft.pastes;
            self.popup = None;
            let remaining = self.stashed_drafts.len();
            if remaining == 0 {
                self.push(t("草稿已恢复", "Draft restored"), Tone::Muted);
            } else {
                self.push(
                    tr!(
                        "草稿已恢复 · 暂存栈还有 {} 条"
                            | "Draft restored · {} still stashed",
                        remaining
                    ),
                    Tone::Muted,
                );
            }
        }
    }

    /// Commands worth keeping in the ↑/↓ input-box history: not exits, context resets or
    /// restarts (nothing to recall afterwards), and not usage errors — a command typed with no
    /// arguments whose bare form only prints a usage line (/model, /effort, /smart …)
    pub(super) fn slash_worth_recording(head: &str, rest: &str) -> bool {
        !matches!(
            head,
            "/exit" | "/quit" | ":q" | "/exit-purge" | "/purge" | "/clear" | "/restart" | "/help" | "/?"
        ) && !(rest.is_empty()
            && matches!(
                head,
                "/model" | "/effort" | "/smart" | "/fast" | "/lastmodel"
            ))
    }

    /// The status bar's first span: the history emoji (`H` in ASCII mode), a click target
    /// for /history.
    pub(super) fn history_label(&self) -> String {
        format!(" {} ", if self.ascii { "H" } else { "🕘" })
    }

    /// `/history`: every prompt of this conversation on its own line, oldest first — the
    /// newest at the bottom and selected — in the completion popup's place above the input.
    pub(super) fn open_history(&mut self) {
        let mut items = Vec::new();
        let mut lines = Vec::new();
        for (i, l) in self.chat_lines().iter().enumerate() {
            if l.tone != Tone::User || l.notice || l.wordmark {
                continue;
            }
            // a long prompt is shown collapsed; its full text is what the list names
            let text = l.output.clone().unwrap_or_else(|| l.text.clone());
            let text = text.strip_prefix("❯ ").unwrap_or(&text);
            items.push(text.split_whitespace().collect::<Vec<_>>().join(" "));
            lines.push(i);
        }
        if items.is_empty() {
            self.push(t("还没有输入记录", "No prompts typed yet"), Tone::Muted);
            return;
        }
        let n = items.len();
        self.popup = Some(Popup {
            items,
            descs: vec![String::new(); n],
            sel: n - 1,
            kind: PopKind::History,
            inserts: Vec::new(),
            cycling: false,
            arg_start: 0,
            lines,
        });
    }

    /// Scroll so that chat line `line` starts at the top of the view, as far back as the view
    /// allows; a line that is in the last screenful already stays where it is. Once the chat
    /// is scrolled back the ↓ pill takes a row of it, and that row is accounted for.
    pub(super) fn jump_to_line(&mut self, line: usize) {
        let total = self.chat_rows.len();
        let Some(first) = self.chat_rows.iter().position(|r| r.line >= line) else {
            return;
        };
        let pill_now = usize::from(self.scroll_back > 0);
        let after = (self.chat_area.height as usize + pill_now).saturating_sub(1);
        if after == 0 {
            return;
        }
        self.scroll_back = total.saturating_sub(after + first);
    }
}
