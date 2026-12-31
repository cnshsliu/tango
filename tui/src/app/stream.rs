use super::*;

impl App {
    /// Throw away everything the attempt that just failed showed on screen. `transport::stream`
    /// emits this for the hubs that answer a transient failure mid-stream: it sends the request
    /// again, and a session stores a message only when it completes, so the retry's answer is a
    /// whole new one — the half sentence, the thinking and the ⚙ rows of calls that never ran
    /// (tools run only after the message commits) must not stay above it.
    pub(super) fn discard_partial(&mut self) {
        // the discarded partial no longer counts toward this turn's output (the ↓ counter)
        let dropped = self.stream.chars().count() as u64 + self.thinking.chars().count() as u64;
        self.turn_chars = self.turn_chars.saturating_sub(dropped);
        std::mem::take(&mut self.stream);
        std::mem::take(&mut self.thinking);
        self.tool_args.clear();
        let open = std::mem::take(&mut self.running_tools);
        self.lines
            .retain(|l| !l.tool_id.as_deref().is_some_and(|id| open.contains(id)));
        self.push_retry(tr!("⟳ 临时错误，重试…" | "⟳ transient error, retrying…"));
        self.output_arrived("retry");
        self.jump_to_bottom();
    }

    pub(super) fn commit_stream(&mut self) {
        if !self.thinking.is_empty() {
            // the whole block is kept; chat_lines shows a collapsed preview until
            // a double-click expands it
            let t = std::mem::take(&mut self.thinking);
            self.push_tool(
                format!("{THINK_ICON} {}", t.trim_end()),
                Tone::Thinking,
                None,
            );
        }
        if self.stream.is_empty() {
            return;
        }
        let s = std::mem::take(&mut self.stream);
        // an automatic background-result turn answers `…` when there is nothing to tell.
        // Keep it out of the transcript; the muted status line already says it was handled.
        if self.background_reconcile_id.is_some() && s.trim() == "…" {
            return;
        }
        let reply = s.trim_end().to_string();
        self.assistant_replies.push(reply.clone());
        self.reply_seq += 1;
        if self.assistant_replies.len() > 20 {
            self.assistant_replies.remove(0);
        }
        let mut in_fence = false;
        let lines: Vec<&str> = s.trim_end().split('\n').collect();
        // ?choice block: lines after the marker up to the first non-option line become
        // the option panel instead of transcript text
        let mut in_choice = false;
        let mut choice_options: Vec<ChoiceOption> = Vec::new();
        let mut choice_preview: Vec<String> = Vec::new();
        let mut last_text = String::new();
        // the option just read was left out (nothing to choose, or a repeat): the indented
        // line under it is its annotation and is left out too
        let mut skipped_option = false;
        let mut i = 0;
        while i < lines.len() {
            let line = lines[i].trim_end();
            if line.trim_start().starts_with("```") {
                in_fence = !in_fence;
                i += 1;
                continue;
            }
            if in_fence {
                skipped_option = false;
                self.push(format!("  {line}"), Tone::Muted);
                i += 1;
                continue;
            }
            // the ?choice marker opens the block wherever it sits in the line
            if !in_choice && let Some(pos) = markers::directive_pos(line, "?choice", true) {
                let before = line[..pos].trim_end();
                if !before.is_empty() {
                    last_text = before.to_string();
                    self.push(before.to_string(), Tone::Text);
                }
                in_choice = true;
                i += 1;
                continue;
            }
            // an open ?choice block eats options, "| " preview lines and indented
            // annotations for the option above
            if in_choice {
                let labels: Vec<&str> = choice_options.iter().map(|o| o.label.as_str()).collect();
                match markers::choice_step(line, skipped_option, &labels) {
                    markers::Step::Option(rest) => {
                        skipped_option = false;
                        choice_options.push(ChoiceOption {
                            label: rest.to_string(),
                            note: None,
                            act: None,
                        });
                        i += 1;
                        continue;
                    }
                    // the model's noise between the real options, or a repeat: dropped
                    markers::Step::Skip => {
                        skipped_option = true;
                        i += 1;
                        continue;
                    }
                    markers::Step::Preview(rest) => {
                        choice_preview.push(rest.to_string());
                        i += 1;
                        continue;
                    }
                    markers::Step::Note(note) => {
                        if let Some(last) = choice_options.last_mut() {
                            last.note = Some(note.to_string());
                        }
                        i += 1;
                        continue;
                    }
                    markers::Step::Await => {
                        // marker seen but no options yet — keep scanning
                        i += 1;
                        continue;
                    }
                    // first non-option line closes the block; fall through to render it
                    markers::Step::Close => {
                        in_choice = false;
                        skipped_option = false;
                    }
                }
            }
            // side suggestion: strip the marker (wherever it sits in the line), keep the
            // text in context, park it in todo
            // ?done: the model judged the worked to-do actually finished — remove it now.
            // It only has to CLOSE the line (`已补测试 ?done`, `✓ ?done`, `- **?done**`);
            // one in the middle of a sentence is the marker being discussed, not a verdict
            if let Some(pos) = markers::done_marker_at(line) {
                let before: String = {
                    let cs: Vec<char> = line[..pos].chars().collect();
                    let deco = cs
                        .iter()
                        .rev()
                        .take_while(|c| markers::is_done_decoration(**c))
                        .count();
                    cs[..cs.len() - deco]
                        .iter()
                        .collect::<String>()
                        .trim_end()
                        .to_string()
                };
                if !before.is_empty() {
                    self.push(before, Tone::Text);
                }
                self.complete_working_todo();
                i += 1;
                continue;
            }
            if let Some(pos) = markers::directive_pos(line, "?todos", true) {
                let before = line[..pos].trim_end();
                if !before.is_empty() {
                    self.push(before.to_string(), Tone::Text);
                }
                // one item per following line until a blank line / another marker / end;
                // rendered as a numbered list AND auto-added to /todo (no per-item confirm)
                let mut items: Vec<String> = Vec::new();
                let first = line[pos + "?todos".len()..].trim();
                if !first.is_empty() {
                    items.push(first.to_string());
                }
                let (more, j) = markers::todos_items(&lines, i);
                items.extend(more.into_iter().map(String::from));
                if !items.is_empty() {
                    // a to-do names something to DO: an offer or a question is split out here and
                    // reported, not recorded
                    let tasks: Vec<String> = items
                        .iter()
                        .filter(|s| !is_not_a_task(s))
                        .cloned()
                        .collect();
                    let skipped = items.len() - tasks.len();
                    let n = tasks.len();
                    if n > 0 {
                        self.push(
                            tr!("📋 已记入待办 {n} 项" | "📋 Added {n} to-dos"),
                            Tone::Success,
                        );
                    }
                    // the chat previews the first few so a long block does not flood the conversation
                    for (k, text) in tasks.iter().enumerate() {
                        if k < TODOS_RENDER_CAP {
                            self.push(format!("  {}. {}", k + 1, text), Tone::Muted);
                        }
                        if !self
                            .todos
                            .iter()
                            .any(|t| matches!(&t.kind, TodoKind::Suggest { text: s } if s == text))
                        {
                            self.todos.push(TodoItem {
                                kind: TodoKind::Suggest { text: text.clone() },
                            });
                        }
                    }
                    if n > TODOS_RENDER_CAP {
                        let rest = n - TODOS_RENDER_CAP;
                        self.push(
                            tr!("  … 其余 {rest} 项已入待办 · /todo 查看"
                                | "  … {rest} more in /todo"),
                            Tone::Muted,
                        );
                    }
                    if skipped > 0 {
                        self.push(
                            tr!("  （{skipped} 条是提问或提议，不是待办，未记入）" | "  ({skipped} were a question or an offer, not a to-do: skipped)"),
                            Tone::Muted,
                        );
                    }
                }
                i = j;
                continue;
            }
            if let Some(pos) = markers::directive_pos(line, "?prune", true) {
                let before = line[..pos].trim_end();
                if !before.is_empty() {
                    self.push(before.to_string(), Tone::Text);
                }
                let (nums, j) = markers::prune_items(&lines, i);
                if !nums.is_empty() {
                    self.prune_todos(&nums);
                }
                i = j;
                continue;
            }
            if let Some(pos) = markers::directive_pos(line, "?suggest", false) {
                let before = line[..pos].trim_end();
                let rest = line[pos + "?suggest".len()..].trim();
                if !before.is_empty() {
                    self.push(before.to_string(), Tone::Text);
                }
                if !rest.is_empty() {
                    let suggestion = rest.to_string();
                    self.push(suggestion.clone(), Tone::Muted);
                    if is_not_a_task(&suggestion) {
                        // shown as the model wrote it, but it is a question/offer, not a task
                        self.push(
                            t("（上面这条是提问或提议，未记入待办）", "（that line is a question or an offer, so it is not on the to-do list）"),
                            Tone::Muted,
                        );
                    } else if !self.todos.iter().any(
                        |t| matches!(&t.kind, TodoKind::Suggest { text } if *text == suggestion),
                    ) {
                        self.todos.push(TodoItem {
                            kind: TodoKind::Suggest { text: suggestion },
                        });
                    }
                }
                i += 1;
                continue;
            }
            // table run: consecutive | rows (the |---| separator row folds into a rule)
            if line.trim_start().starts_with('|') {
                let mut run = vec![line.trim()];
                while i + 1 < lines.len() && lines[i + 1].trim_start().starts_with('|') {
                    i += 1;
                    run.push(lines[i].trim());
                }
                Self::push_table(self, &run);
                i += 1;
                continue;
            }
            if line.starts_with('#') {
                let (t, links) = take_links(line.trim_start_matches('#').trim());
                self.push_linked(t, Tone::Selected, links);
                i += 1;
                continue;
            }
            let t = line.replace("**", "").replace('`', "");
            let (t, links) = take_links(&t);
            last_text = t.clone();
            self.push_linked(t, Tone::Text, links);
            i += 1;
        }
        if !choice_options.is_empty() {
            // Whether the ask came with its own question. A bare `?choice` block does not: the
            // panel then titles itself with the standing label (「Tango 在等你选择」), which
            // describes the UI, not the decision — so it can title a panel but must never become a
            // to-do row.
            let has_question = !last_text.is_empty();
            let question = if has_question {
                last_text
            } else {
                Self::waiting_label(self.chat_language())
            };
            self.choices = Some(Choices {
                question: question.clone(),
                preview: choice_preview.clone(),
                options: choice_options.clone(),
                sel: 0,
                suggest: None,
                predicted: false,
                quick: false,
            });
            self.choices_collapsed = false;
            // A real ask is findable forever: park one per ask in todo. Only when it names what
            // it is asking — a row reading 「Tango 在等你选择」 says the model is waiting, which is
            // not something anyone can do, and it lingers long after the panel is gone.
            let already = self.todos.iter().any(|t| matches!(&t.kind,
                TodoKind::Choice { question: q, options: o, .. } if *q == question && *o == choice_options));
            if has_question && !already {
                self.todos.push(TodoItem {
                    kind: TodoKind::Choice {
                        question,
                        preview: choice_preview,
                        options: choice_options,
                    },
                });
            }
        }
        // A reply that merely ends on a question mark is NOT recorded. The list holds explicit
        // to-do items only: the user's own notes (`/todo <text>`, todos.json) and what the model
        // marks itself (`?choice`, `?suggest`, `?todos`). Inferring a task from trailing
        // punctuation was a guess, and it was wrong often enough to be noise — a closing
        // 要不要我顺手…？ is an offer, and a question about the work is a question, not a task.
        if !reply.is_empty() {
            self.push("[Copy]", Tone::Muted);
            if let Some(line) = self.lines.last_mut() {
                line.copy_text = Some(reply);
            }
        }
    }

    /// Keep a markdown table as `| cell | cell |` rows. Column widths depend on the
    /// terminal, so the actual grid is ratatui's `Table` at draw time
    /// (`render_markdown_table`); storing the padded line here wrapped the whole row
    /// at the screen edge and the columns fell apart.
    pub(super) fn push_table(&mut self, run: &[&str]) {
        let owned: Vec<String> = run.iter().map(|l| (*l).to_string()).collect();
        let rows = parse_pipe_rows(&owned);
        if rows.len() < 2 {
            // not a real table — keep the raw pipes as plain lines
            for l in run {
                self.push(*l, Tone::Text);
            }
            return;
        }
        for (n, (_, cells)) in rows.iter().enumerate() {
            let line = format!("| {} |", cells.join(" | "));
            let style = if n == 0 { Tone::Selected } else { Tone::Text };
            self.push(line, style);
        }
    }

    pub(super) fn hhmm(&self) -> String {
        // local time (the old hardcoded UTC+8 broke for any other timezone)
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0) as i64;
        let offset = local_utc_offset_seconds();
        let local = (secs + offset).rem_euclid(86_400);
        format!("[{:02}:{:02}]", local / 3600, (local / 60) % 60)
    }
    pub(super) fn push(&mut self, text: impl Into<String>, tone: Tone) {
        let ts = self.hhmm();
        for line in text.into().split('\n') {
            self.lines.push(ChatLine {
                text: line.to_string(),
                tone,
                links: Vec::new(),
                original_prompt: None,
                ts: Some(ts.clone()),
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
                copy_text: None,
            });
        }
    }

    /// One committed line carrying clickable links (commit_stream's markdown
    /// fallthrough). The text is already a single line — no `\n` split.
    pub(super) fn push_linked(&mut self, text: String, tone: Tone, links: Vec<LinkRef>) {
        self.lines.push(ChatLine {
            text,
            tone,
            links,
            original_prompt: None,
            ts: Some(self.hhmm()),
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
            copy_text: None,
        });
    }

    /// A retry line is the newest thing shown: the next attempt replaces it in place, so a
    /// run of retries stays one line — a timeout or a stalled stream (`connection timed out`,
    /// `stream stalled: no data for 180s`) is a retry like any other and reads the same way.
    /// Output between two retries means the older line is history (the turn's own text after
    /// it) and it stays.
    pub(super) fn push_retry(&mut self, text: String) {
        let retry = |l: &ChatLine| l.tone == Tone::Muted && l.text.starts_with("⟳ ");
        if self.lines.last().is_some_and(retry) {
            self.lines.pop();
        }
        self.push(text, Tone::Muted);
    }

    pub(super) fn push_tool(&mut self, text: impl Into<String>, tone: Tone, output: Option<String>) {
        self.lines.push(ChatLine {
            text: text.into(),
            tone,
            links: Vec::new(),
            original_prompt: None,
            ts: Some(self.hhmm()),
            output,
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
            copy_text: None,
        });
    }

    pub(super) fn push_user(&mut self, text: &str) {
        let chars = text.chars().count();
        let line_count = text.lines().count();
        if chars > 600 || line_count > 8 {
            let preview = text.lines().take(2).collect::<Vec<_>>().join(" ⏎ ");
            let preview = preview.chars().take(160).collect::<String>();
            self.push_tool(
                tr!("❯ [粘贴 {chars} 字 · {line_count} 行 · ctrl+o/双击展开]\n  {preview} …" | "❯ [Pasted {chars} characters · {line_count} lines · ctrl+o/double-click to expand]\n  {preview} …"),
                Tone::User,
                Some(text.to_string()),
            );
        } else {
            // one ChatLine (one bubble) whose newlines the wrapper turns into real rows;
            // markdown links and images render as styled chips here too, with the syntax
            // stripped from the display text (the prompt itself is unchanged)
            let (body, links) = take_links(text);
            self.push_tool(format!("❯ {body}"), Tone::User, None);
            if let Some(line) = self.lines.last_mut() {
                line.links = links;
                line.original_prompt = Some(text.to_string());
            }
        }
        if let Some(line) = self.lines.last_mut() {
            line.prompt_state = Some(PromptState::Draft);
        }
    }

    /// One-dimension summary of a tool call for its status line.
    /// The ⚙ line's text for a call, plus the full detail when the line had to cut
    /// it: a bash command longer than one line or BRIEF_CHARS shows its first line
    /// and how much was left out; the rest lives in the viewer and transcript.
    pub(super) fn call_brief(input: &Value) -> (String, String) {
        let full = Self::call_summary(input);
        (fit_call(&full, BRIEF_CHARS), full)
    }

    /// A tool result that only says the user's interrupt killed it — shown as a
    /// warning, not an error (`[exit null]` is what older sessions recorded).
    pub(super) fn interrupted_output(output: Option<&str>) -> bool {
        tango_core::tool_brief::interrupted(output)
    }

    pub(super) fn string_array(v: &Value) -> Vec<String> {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn call_summary(input: &Value) -> String {
        let summary = tango_core::tool_brief::call_summary(input);
        if summary.background {
            format!("{}{}", summary.text, t(" · 后台", " · background"))
        } else {
            summary.text
        }
    }

    /// Lightweight markdown commit: fences become indented gray blocks (markers stripped),
    /// headings turn bold, ** and ` markers vanish, `|` tables are kept as rows and drawn
    /// later with ratatui's `Table` (each cell wraps inside its column). One style per line,
    /// except markdown link labels, which draw in the accent + underline and open on
    /// double-click (see take_links / link_at).
    /// The language the conversation is written in, from the newest user prompt
    /// that has letters: CJK ideographs alone → Chinese, kana → Japanese, hangul →
    /// Korean, otherwise English. Chat lines the TUI itself wrote (tools, notices,
    /// recaps) are skipped, and so is the tab lead-in itself (it would otherwise
    /// pin the language after one press).
    pub(super) fn chat_language(&self) -> ChatLang {
        for line in self.lines.iter().rev() {
            if line.tone != Tone::User || line.wordmark || line.notice {
                continue;
            }
            let text = line.text.strip_prefix("❯ ").unwrap_or(&line.text);
            let text = Self::strip_tab_lead(text);
            if let Some(l) = ChatLang::of(text) {
                return l;
            }
        }
        ChatLang::default()
    }
}
