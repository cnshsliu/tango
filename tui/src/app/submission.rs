use super::*;

impl App {
    /// /commit-push and /commit-pr go out as a prompt: during a turn they queue the way Enter
    /// does, instead of a second prompt overwriting the running one's id
    pub(super) fn commit_prompt(&mut self, serve: &mut Serve, prompt: &str, label: Option<String>) {
        if self.busy {
            self.enqueue_prompt(prompt.to_string(), vec![], label);
        } else {
            self.submit_prompt_display(serve, prompt.to_string(), label, vec![]);
        }
    }

    /// A prompt joins the local queue: sent in order when the running turn finishes
    pub(super) fn enqueue_prompt(&mut self, text: String, images: Vec<String>, label: Option<String>) {
        self.enqueue_prompt_with_choice(text, images, label, None);
    }

    pub(super) fn enqueue_prompt_with_choice(
        &mut self,
        text: String,
        images: Vec<String>,
        label: Option<String>,
        choice: Option<Choices>,
    ) {
        self.local_queue.push(QueuedPrompt {
            text,
            images,
            label,
            choice,
            todo: None,
        });
        // a new arrival opens the manager (the expanded list inside the box) unless a more
        // urgent surface owns the box's rule; otherwise no chat line — the count above the
        // input already says something is waiting
        self.open_queue_on_arrival();
    }

    /// While a turn runs the queue is the surface to watch: a freshly queued prompt shows
    /// the expanded list (the manager inside the input box), not the collapsed count line.
    /// A permission request, a picker or a pending question keeps the box's rule (the queue
    /// steps aside when they appear), so nothing forces it open over them.
    ///
    /// Typing takes precedence: a draft in the box closes the manager, because its row keys
    /// (enter steers, d deletes…) must not eat what is being written. The box is cleared on
    /// every queueing path, so it holds only fresh input from here on.
    pub(super) fn open_queue_on_arrival(&mut self) {
        if !self.busy {
            return;
        }
        if !self.input.is_empty() {
            // fresh typing: the draft wins, the list steps aside
            self.queue_manage = false;
            self.queue_buttons.clear();
            return;
        }
        if self.queue_manage
            || self.permission.is_some()
            || self.picker.is_some()
            || self.choices_pending()
        {
            return;
        }
        self.queue_manage = true;
        // the manager's keyboard selection follows the newest arrival, not a clamped row
        self.queue_sel = self.local_queue.len().saturating_sub(1);
        self.close_other_managers(Manager::Queue);
    }

    /// Slash commands kept while a turn ran (WAITS_FOR_TURN) go out now, in the order typed;
    /// one that starts a turn of its own (/review, /btw) makes the rest wait again — run_slash
    /// puts them back on the list, and that turn's end calls this again
    pub(super) fn run_deferred(&mut self, serve: &mut Serve) {
        for cmd in std::mem::take(&mut self.deferred) {
            self.run_slash(&cmd, serve);
        }
    }

    /// A turn (or side question) ended: slash commands kept while it ran go out first, in the
    /// order typed, then the next queued prompt — unless one of those started a turn, which
    /// ends the same way and drains the rest then
    pub(super) fn turn_over(&mut self, serve: &mut Serve) {
        self.run_deferred(serve);
        if self.busy {
            return;
        }
        if let Some(next) = self.local_queue.first().cloned() {
            self.local_queue.remove(0);
            if let Some(todo) = next.todo {
                self.working_todo = Some(todo);
            }
            self.submit_prompt_display_with_choice(
                serve,
                next.text,
                next.label,
                next.images,
                next.choice,
            );
            // the last queued ask just went out: an open manager has nothing left
            if self.local_queue.is_empty() {
                self.queue_manage = false;
                self.queue_buttons.clear();
            }
        }
    }

    pub(super) fn submit_text(&mut self, serve: &mut Serve, text: String, images: Vec<String>) {
        // a new round: its own cost starts at zero (the session total stays)
        self.turn_cost_usd = 0.0;
        self.turn_cost_cny = None;
        self.submit_prompt_display(serve, text, None, images);
    }

    /// submit_text with an optional display override: preset prompts send their full
    /// instructions to the model but read as one short labeled line in the chat.
    pub(super) fn submit_prompt_display(
        &mut self,
        serve: &mut Serve,
        text: String,
        display: Option<String>,
        images: Vec<String>,
    ) {
        self.submit_prompt_display_with_choice(serve, text, display, images, None);
    }

    pub(super) fn submit_prompt_display_with_choice(
        &mut self,
        serve: &mut Serve,
        text: String,
        display: Option<String>,
        images: Vec<String>,
        choice: Option<Choices>,
    ) {
        // a note under the input explained the last thing typed there; a new prompt moves on
        self.input_note = None;
        self.turn_started = Some(std::time::Instant::now());
        self.turn_chars = 0;
        self.last_output = self.turn_started;
        let choice = choice.filter(|c| !c.quick && !c.predicted && c.suggest.is_none());
        // a new prompt answers whatever was on screen; an unanswered choice stays
        // parked in todo for explicit handling
        self.choices = None;
        // a queued own answer (Tab or the own-answer line while a turn ran) settles its ask
        // like one sent at once, and the model gets the words alone, lead-in or not
        let text = match Self::split_tab_lead(text.trim_start()) {
            (bare, true) => {
                let bare = bare.trim().to_string();
                self.retire_answered_ask(text.trim_start(), &bare);
                bare
            }
            _ => text,
        };
        let answer = text.trim().to_string();
        let mut display = display;
        if choice.is_some() && display.is_none() {
            display = Some(answer.clone());
        }
        // pin what we're working on: the label, or the first line capped for the status bar
        let first = text.lines().next().unwrap_or("").to_string();
        let shown: String = display
            .clone()
            .unwrap_or_else(|| first.chars().take(48).collect());
        self.current_prompt = Some(shown);
        // a commit-family turn remembers the tree it started from: ending with that tree
        // unchanged means the model found nothing of this work to commit, and the idle
        // rule's commit label retires until the tree changes again
        if matches!(
            display.as_deref(),
            Some("/commit" | "/commit-push" | "/commit-pr" | "/commit-push-test")
        ) {
            self.commit_turn_sig = self.git_sig.clone();
        }
        if let Some(c) = &choice {
            self.push_choice_reference(c, &answer);
        }
        let chat_row = display.clone().unwrap_or_else(|| text.clone());
        self.push_user(&chat_row);
        let user_line = self.lines.len().saturating_sub(1);
        self.jump_to_bottom();
        self.busy = true;
        self.turn_begun();
        self.note_user_prompt_sent();
        let mut extras = prompt_extras(text, images);
        if let Some(d) = display {
            extras.push(("display", Value::String(d)));
        }
        if let Some(c) = &choice
            && let Some(q) = Self::choice_question(c, self.chat_language())
        {
            extras.push(("choiceQuestion", Value::String(q)));
        }
        self.prompt_id = serve.command("prompt", extras);
        if let Some(line) = self.lines.get_mut(user_line) {
            line.prompt_state = Some(PromptState::Running);
        }
    }

    pub(super) fn send_prompt(&mut self, serve: &mut Serve) {
        let (text, images) = self.take_submission();
        let choice = self.choice_for_reply(&text);
        // Tab's lead-in ("关于…Tango 在等你选择: ") frames the answer in the box; the
        // model gets the answer alone — and nothing goes out while it is still empty
        let head = text.trim_start();
        let (bare, led) = match Self::split_tab_lead(head) {
            (bare, true) => (bare.trim().to_string(), true),
            _ => (text.clone(), false),
        };
        if led && bare.is_empty() && images.is_empty() {
            self.toast(t(
                "请写下你的回答，或直接选一个选项",
                "Type your answer, or pick an option",
            ));
            return;
        }
        if led {
            // the answer settles the ask it quotes — Tab's, or the panel's own-answer line
            self.retire_answered_ask(head, &bare);
        }
        let mut text = if led { bare } else { text };
        if text.trim().is_empty() && images.is_empty() {
            return;
        }
        // sending from a recalled entry: the unsent draft returns to the box after
        let draft = self.take_history_draft();
        self.clear_input();
        let typed = text.clone();
        let trimmed = text.trim().to_string();
        if matches!(trimmed.as_str(), "/smart" | "/fast" | "/lastmodel") {
            self.push(
                t(
                    "用法：/smart <提示词> · /fast <提示词> · /lastmodel <提示词>",
                    "usage: /smart <prompt> · /fast <prompt> · /lastmodel <prompt>",
                ),
                Tone::Muted,
            );
            self.restore_draft(draft);
            return;
        }
        // one-shot model switch: the prompt after the prefix runs on that model for this
        // round only; the session's own model is what the next prompt uses again
        let mut one_shot: Option<String> = None;
        if let Some((sel, prompt)) = self.parse_one_shot(&trimmed) {
            match sel {
                Some(s) => one_shot = Some(s),
                None => self.push(
                    t(
                        "还没有单次切换过的模型 · 这句用当前模型",
                        "no one-shot model remembered yet · this prompt uses the current model",
                    ),
                    Tone::Warning,
                ),
            }
            text = prompt;
        }
        if text.trim().starts_with('/') || text.trim() == ":q" {
            self.run_slash(&text, serve);
            self.restore_draft(draft);
            return;
        }
        // !cmd: run it in the local shell, not as a prompt to the model
        if let Some(cmd) = text.trim().strip_prefix('!') {
            let cmd = cmd.trim();
            if !cmd.is_empty() {
                self.push_user(&format!("! {cmd}"));
                self.jump_to_bottom();
                let id = serve.command("shell", vec![("command", Value::String(cmd.into()))]);
                self.pending.push((id, Pending::Shell));
            }
            self.restore_draft(draft);
            return;
        }
        self.send_prompt_now(serve, text, images, one_shot, typed, choice);
        self.restore_draft(draft);
    }

    /// `/model <id> <prompt>`, `/smart <prompt>` and `/fast <prompt>` prefix a prompt with a
    /// model switch that lasts one round; `/lastmodel <prompt>` reuses the last one-shot model.
    /// Returns the selector and the prompt text (None for `/lastmodel` when none was used yet).
    pub(super) fn parse_one_shot(&self, head: &str) -> Option<(Option<String>, String)> {
        let (cmd, rest) = head.split_once(char::is_whitespace)?;
        let cmd = cmd.to_lowercase();
        let rest = rest.trim();
        if rest.is_empty() {
            return None;
        }
        match cmd.as_str() {
            "/smart" | "/fast" => Some((
                Some(cmd.trim_start_matches('/').to_string()),
                rest.to_string(),
            )),
            "/lastmodel" => Some((
                Some(self.last_one_shot_model.clone()).filter(|m| !m.is_empty()),
                rest.to_string(),
            )),
            "/model" => {
                let (name, prompt) = rest.split_once(char::is_whitespace)?;
                let prompt = prompt.trim();
                if prompt.is_empty() {
                    return None;
                }
                // leave the existing `/model <fuzzy words> [effort]` switch alone: a one-shot
                // names an explicit id (`provider/name`) or a known group
                let known = name.contains('/')
                    || matches!(name, "smart" | "fast")
                    || self.arg_groups.iter().any(|g| g == name)
                    || self.arg_models.iter().any(|m| m == name);
                if !known {
                    return None;
                }
                let only_switch = prompt.split_whitespace().all(|w| {
                    matches!(
                        w,
                        "--session"
                            | "-s"
                            | "off"
                            | "none"
                            | "minimal"
                            | "low"
                            | "medium"
                            | "high"
                            | "xhigh"
                            | "max"
                    )
                });
                if only_switch {
                    return None;
                }
                Some((Some(name.to_string()), prompt.to_string()))
            }
            _ => None,
        }
    }

    /// Send a prompt now. `one_shot` names the model (or group) for this one round only;
    /// `history` is what up-arrow keeps (the typed line, prefix included).
    pub(super) fn send_prompt_now(
        &mut self,
        serve: &mut Serve,
        text: String,
        images: Vec<String>,
        one_shot: Option<String>,
        history: String,
        choice: Option<Choices>,
    ) {
        if self.prompt_history.last() != Some(&history) {
            self.prompt_history.push(history);
        }
        let choice = choice.filter(|c| !c.quick && !c.predicted && c.suggest.is_none());
        let (expanded, warns) = Self::expand_at(&text, self.serve_cwd.as_deref());
        for w in warns {
            self.push(format!("! {w}"), Tone::Muted);
        }
        // pin what we're working on: first line of the ask, capped for the status bar
        let first = text.lines().next().unwrap_or("").to_string();
        self.current_prompt = Some(first.chars().take(48).collect());
        if let Some(c) = &choice {
            self.push_choice_reference(c, &text);
        }
        self.push_user(&text);
        let user_line = self.lines.len().saturating_sub(1);
        self.jump_to_bottom();
        self.busy = true;
        self.turn_started = Some(std::time::Instant::now());
        self.turn_chars = 0;
        self.last_output = self.turn_started;
        self.turn_begun();
        self.note_user_prompt_sent();
        let mut extras = prompt_extras(expanded, images);
        if let Some(sel) = one_shot {
            extras.push(("oneShotModel", Value::String(sel)));
        }
        if let Some(c) = &choice {
            extras.push(("display", Value::String(text.clone())));
            if let Some(q) = Self::choice_question(c, self.chat_language()) {
                extras.push(("choiceQuestion", Value::String(q)));
            }
        }
        self.prompt_id = serve.command("prompt", extras);
        if let Some(line) = self.lines.get_mut(user_line) {
            line.prompt_state = Some(PromptState::Running);
        }
    }
}
