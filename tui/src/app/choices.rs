use super::*;

impl App {
    /// "Tango 在等你选择" — the panel title and the stand-in question when the model
    /// wrote nothing before `?choice`.
    pub(super) fn waiting_label(lang: ChatLang) -> String {
        lang.waiting().to_string()
    }

    /// The choice panel's title, in the conversation's language.
    pub(super) fn choice_title(&self) -> String {
        if let Some(c) = self.choices.as_ref().filter(|c| c.predicted || c.quick) {
            let label = if c.quick {
                t("下一步 · 选中即发送", "Next step · picking one sends it")
            } else {
                t("可能的下一句", "Likely next replies")
            };
            return format!("⚡ {label}");
        }
        let label = Self::waiting_label(self.chat_language());
        if self.ascii {
            format!("? {label}")
        } else {
            format!("❓ {label}")
        }
    }

    /// The choices panel's own-answer line (its last row): where the typing shows while the
    /// panel is open — the input box hides its draft then. Empty, a muted invitation; otherwise
    /// the words alone (Tab's lead-in is implicit), scrolled so the cursor stays in view, and
    /// the terminal cursor sits in it. Enter sends; see the own-answer arm in `key`.
    pub(super) fn draw_own_answer(&self, f: &mut Frame, row: Rect) {
        let pen = if self.ascii { "> " } else { "✎ " };
        let pen_w = display_width(pen) as u16;
        let muted = self.theme.style(Tone::Muted);
        let empty = self.input.is_empty();
        let (text, cursor_col) = if empty {
            (
                tr!("其他：直接写你的回答，enter 发送"
                    | "Or write your own answer — enter sends it"),
                0,
            )
        } else {
            let chars: Vec<char> = self.input.clone();
            Self::own_answer_window(
                &chars,
                self.cursor,
                row.width.saturating_sub(pen_w).max(1) as usize,
            )
        };
        let style = if empty {
            muted
        } else {
            self.theme.style(Tone::Text)
        };
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(pen, muted),
                Span::styled(text, style),
            ])),
            row,
        );
        let cx = row.x + pen_w + cursor_col as u16;
        if cx < row.x + row.width {
            f.set_cursor_position(Position::new(cx, row.y));
        }
    }

    /// The own-answer line's contents in `width` columns: `(shown, cursor_col)`, the cursor
    /// (char index `cursor` of `chars`, which may be the end) kept in view. Only the cursor's
    /// row of a pasted multi-row draft shows, and `…` stands for whatever is cut off — rows
    /// above or below, or columns scrolled out on either side.
    pub(super) fn own_answer_window(chars: &[char], cursor: usize, width: usize) -> (String, usize) {
        use unicode_width::UnicodeWidthChar;
        let cw = |c: char| c.width().unwrap_or(0);
        let cols = |cs: &[char]| cs.iter().map(|&c| cw(c)).sum::<usize>();
        let cursor = cursor.min(chars.len());
        // the cursor's row of the draft
        let (mut start, mut end) = (0, chars.len());
        for (i, &c) in chars.iter().enumerate() {
            if c != '\n' {
                continue;
            }
            if i < cursor {
                start = i + 1;
            } else {
                end = i;
                break;
            }
        }
        let row = &chars[start..end];
        let cir = cursor - start; // the cursor as an index into the row
        let lead = usize::from(start > 0);
        let tail = usize::from(end < chars.len());
        if lead + cols(row) + tail < width {
            let mut shown = String::new();
            if lead > 0 {
                shown.push('…');
            }
            shown.extend(row.iter());
            if tail > 0 {
                shown.push('…');
            }
            return (shown, lead + cols(&row[..cir]));
        }
        // wider than the line: a window around the cursor, "…" on each cut side; two columns
        // stay free for the leading "…" and for the cursor's own cell at the end
        let budget = width.saturating_sub(2);
        let (mut s, mut e) = (cir, cir);
        let mut right = 0;
        while e < row.len() && right + cw(row[e]) <= budget {
            right += cw(row[e]);
            e += 1;
        }
        let mut left = 0;
        while s > 0 && left + cw(row[s - 1]) + right <= budget {
            left += cw(row[s - 1]);
            s -= 1;
        }
        let mut shown = String::new();
        let head = usize::from(s > 0 || lead > 0);
        if head > 0 {
            shown.push('…');
        }
        shown.extend(&row[s..e]);
        if e < row.len() || tail > 0 {
            shown.push('…');
        }
        (shown, head + cols(&row[s..cir]))
    }

    /// What Tab puts in the input box so the user can write their own answer
    /// instead of picking an option: the ask as a lead-in that ends in ": ", in the
    /// conversation's language — `关于要改吗，Tango 在等你选择: `, `About: ship it now? The
    /// model is waiting for your choice: `. A closing ? / ？ of the question is
    /// dropped; a question that is only the stand-in label gets no "关于".
    /// A stand-in ask: nothing was written before `?choice`, so the question is only the
    /// waiting label (or empty) — the panel's title already says it.
    pub(super) fn is_stand_in_ask(question: &str, lang: ChatLang) -> bool {
        let q = question.trim();
        q == lang.waiting() || q.is_empty()
    }

    /// The quote lead-in for the user's own answer: none for a predictions panel
    /// (there is no ask to quote), the ask's wording for a `?choice`.
    pub(super) fn panel_lead(c: &Choices, lang: ChatLang) -> String {
        if c.predicted || c.quick {
            String::new()
        } else {
            Self::amend_lead(&c.question, lang)
        }
    }

    pub(super) fn amend_lead(question: &str, lang: ChatLang) -> String {
        let q = question.trim();
        let waiting = lang.waiting();
        if Self::is_stand_in_ask(q, lang) {
            return format!("{waiting}: ");
        }
        let q = q.trim_end_matches(['?', '？']).trim_end();
        format!("{}{q}{}{waiting}: ", lang.about(), lang.about_sep())
    }

    /// An option number followed by a separator and more words on the panel's own-answer
    /// line — `1 /path/file.pdf`, `2，再补一句`, `3: …`, `1+…`: the option is carried along
    /// with the user's supplement in one prompt (the option's label, then the supplement on
    /// the next line). Returns the option's zero-based index and the trimmed supplement.
    ///
    /// A number run together with other characters (`1个文件`) is not a pick — the text
    /// stays the user's own answer, as before. Out-of-range numbers and rows that do not
    /// send their label (a 下一步 preset, a suggestion's 接受/忽略, the explain row) are the
    /// same: own answer, never a silent pick.
    pub(super) fn choice_with_note(text: &str, c: &Choices) -> Option<(usize, String)> {
        const SEPS: &[char] = &[',', '，', ':', '：', ';', '；', '+', '＋', '、', '—', '|'];
        let s = text.trim_start();
        let digits: String = s.chars().take_while(|ch| ch.is_ascii_digit()).collect();
        if digits.is_empty() {
            return None;
        }
        let rest = s.get(digits.len()..)?;
        let first = rest.chars().next()?;
        if !(first.is_whitespace() || SEPS.contains(&first)) {
            return None;
        }
        let note = rest
            .trim_start_matches(|ch: char| ch.is_whitespace() || SEPS.contains(&ch))
            .trim_end();
        if note.is_empty() {
            return None;
        }
        let idx = digits.parse::<usize>().ok()?.checked_sub(1)?;
        let opt = c.options.get(idx)?;
        if opt.act.is_some() || c.suggest.is_some() {
            return None;
        }
        Some((idx, note.to_string()))
    }

    /// `(answer, true)` when `text` is Tab's lead-in followed by the user's answer:
    /// the lead-in is `<about>…<waiting>: ` — cut at the FIRST `<waiting>: ` after
    /// the `<about>` opener, so an answer that repeats the phrase stays whole. A stand-in
    /// ask (nothing was written before `?choice`) leads with `<waiting>: ` alone: that
    /// opener counts too.
    pub(super) fn split_tab_lead(text: &str) -> (&str, bool) {
        for lang in ChatLang::ALL {
            let mark = format!("{}: ", lang.waiting());
            if let Some(rest) = text.strip_prefix(&mark) {
                return (rest, true);
            }
            let Some(head) = text.strip_prefix(lang.about()) else {
                continue;
            };
            if let Some(n) = head.find(&mark) {
                return (&head[n + mark.len()..], true);
            }
        }
        (text, false)
    }

    /// Undo `amend_lead` for a text that starts with it (so a language guess or a
    /// resend never reads the lead-in as the user's words).
    pub(super) fn strip_tab_lead(text: &str) -> &str {
        Self::split_tab_lead(text).0
    }
    /// A question is on screen (the panel holds the box's rule): other panels step aside.
    pub(super) fn choices_pending(&self) -> bool {
        self.choices
            .as_ref()
            .is_some_and(|_| !self.choices_collapsed)
    }
    pub(super) fn pick_choice(&mut self, serve: &mut Serve, idx: usize) {
        let Some(c) = self.choices.take() else { return };
        // the built-in explain row (one past the model's options): ask for a
        // detailed walkthrough of every option ending in the same ?choice
        // block again — the ask itself is not answered
        if idx == c.options.len() && c.suggest.is_none() && !c.predicted && !c.quick {
            let numbered: Vec<String> = c
                .options
                .iter()
                .enumerate()
                .map(|(i, o)| format!("{}. {}", i + 1, o.label))
                .collect();
            let prompt = tr!(
                "请逐项详细解释这组选项：\n{}\n对每一项说明：它具体会做什么、做了之后发生什么（含风险与代价）、什么情况下该选它。解释完成后，把同一组选项再用 ?choice 块原样给出（若解释让你发现某项表述有误导，可修正措辞后给出完整选项组），不要引入新选项。"
                    | "Explain each of these options in detail:\n{}\nFor each one say: what it concretely does, what happens afterwards (including risks and costs), and when to choose it. When the explanation is done, give the same set of options again, unchanged, as a ?choice block (if writing the explanation shows that an option is misleading, fix its wording and then give the complete set); do not introduce new options.",
                numbered.join("\n")
            );
            self.submit_text(serve, prompt, vec![]);
            return;
        }
        let Some(pick) = c.options.get(idx).cloned() else {
            self.choices = Some(c);
            return;
        };
        if let Some(act) = pick.act {
            self.run_quick_act(serve, act, &pick.label);
            return;
        }
        // a suggest panel's options are fixed: 接受 executes, 忽略 just retires it
        if let Some(text) = &c.suggest {
            self.retire_panel_item(&c);
            if pick.label == t("接受", "Accept") {
                // the suggestion names a task: mark it as the worked to-do so the reply's
                // ?done also closes an identical /todo note (the same thing parked twice)
                self.working_todo = Some(text.clone());
                self.submit_text(
                    serve,
                    tr!("请执行这条建议：{text}" | "Please carry out this suggestion: {text}"),
                    vec![],
                );
            } else {
                self.arm_pending_panel();
            }
            return;
        }
        self.retire_panel_item(&c);
        self.submit_prompt_display_with_choice(
            serve,
            pick.label.clone(),
            Some(pick.label),
            vec![],
            Some(c),
        );
    }

    /// The ?choice a framed answer is answering, when the message starts with that panel's
    /// own lead-in. Only real model asks qualify: 下一步 presets and predictions have no
    /// question/answer record of their own.
    pub(super) fn choice_for_reply(&self, text: &str) -> Option<Choices> {
        let c = self.choices.as_ref()?;
        if c.quick || c.predicted || c.suggest.is_some() {
            return None;
        }
        let head = text.trim_start();
        ChatLang::ALL
            .iter()
            .any(|&l| head.starts_with(&Self::amend_lead(&c.question, l)))
            .then(|| c.clone())
    }

    pub(super) fn choice_question(c: &Choices, lang: ChatLang) -> Option<String> {
        (!Self::is_stand_in_ask(&c.question, lang)).then(|| c.question.clone())
    }

    pub(super) fn choice_chosen(c: &Choices, answer: &str) -> Option<usize> {
        c.options.iter().position(|o| {
            answer == o.label || answer.starts_with(&format!("{}\n", o.label))
        })
    }

    /// The visual record left in the conversation once a ?choice is answered. It lives only in
    /// the TUI's line buffer (and is rebuilt from the stored assistant block on resume): never
    /// in a model message, so the option list cannot leak back into the context.
    pub(super) fn push_choice_reference(&mut self, c: &Choices, answer: &str) {
        let lang = self.chat_language();
        let row = |app: &mut Self, text: String, tone: Tone| {
            app.push_tool(text, tone, None);
            if let Some(line) = app.lines.last_mut() {
                line.ts = None;
            }
        };
        if let Some(q) = Self::choice_question(c, lang) {
            row(self, format!("  ▏{}", tr!("问题：{q}" | "Question: {q}")), Tone::Text);
        }
        for p in &c.preview {
            row(self, format!("  ▏{p}"), Tone::Muted);
        }
        let chosen = Self::choice_chosen(c, answer);
        for (i, option) in c.options.iter().enumerate() {
            let mark = if chosen == Some(i) { "✓ " } else { "  " };
            let tone = if chosen == Some(i) { Tone::Success } else { Tone::Text };
            row(self, format!("  ▏{mark}{}. {}", i + 1, option.label), tone);
            if let Some(note) = &option.note {
                row(self, format!("  ▏     {note}"), Tone::Muted);
            }
        }
        let flat = answer.lines().collect::<Vec<_>>().join(" · ");
        row(
            self,
            format!("  ▏{}", tr!("↳ 回答：{flat}" | "↳ Answer: {flat}")),
            Tone::Text,
        );
    }

    /// The ask behind a panel leaves the todo list: answered — by picking an option, or in
    /// the user's own words (see `retire_answered_ask`).
    pub(super) fn retire_panel_item(&mut self, c: &Choices) {
        if c.quick {
            return; // built-in replies: nothing is parked for them
        }
        if let Some(text) = &c.suggest {
            self.todos
                .retain(|t| !matches!(&t.kind, TodoKind::Suggest { text: s } if s == text));
            return;
        }
        // (appended predictions may have added rows: the parked ask's options are a prefix)
        self.todos.retain(|t| !matches!(&t.kind,
            TodoKind::Choice { question, options, .. }
                if *question == c.question && c.options.len() >= options.len() && c.options[..options.len()] == **options));
    }

    /// A sent message that carries Tab's lead-in answers the panel it quotes in the user's
    /// own words — so that ask (or suggestion) is handled and leaves the todo list. Without
    /// this a suggestion answered in free text took the panel again at the end of the very
    /// turn that answered it. The lead-in is matched against the panel on screen first, then
    /// against every parked ask, so a panel replaced since Tab is still retired.
    pub(super) fn retire_answered_ask(&mut self, sent: &str, bare: &str) {
        let Some(lead) = sent.strip_suffix(bare) else {
            return;
        };
        let lead = lead.trim_end();
        let quotes = |q: &str| {
            ChatLang::ALL
                .iter()
                .any(|&l| Self::amend_lead(q, l).trim_end() == lead)
        };
        if let Some(c) = self.choices.clone()
            && quotes(&c.question)
        {
            self.retire_panel_item(&c);
            // the suggestion was answered in free text: the work is still this task, so a
            // ?done in the reply closes an identical /todo note too
            if let Some(s) = c.suggest {
                self.working_todo = Some(s);
            }
            self.choices = None; // the panel on screen was that ask: it is answered, not parked
            return;
        }
        self.todos.retain(|t| match &t.kind {
            TodoKind::Choice { question, .. } => !quotes(question),
            TodoKind::Suggest { text } => {
                if quotes(&format!("建议：{text}")) || quotes(&format!("Suggestion: {text}")) {
                    self.working_todo = Some(text.clone());
                }
                !(quotes(&format!("建议：{text}")) || quotes(&format!("Suggestion: {text}")))
            }
            _ => true,
        });
    }

    /// At turn end, the first un-handled suggestion takes the panel with a
    /// 接受/忽略 pair — suggestions get the same immediate affordance as choices.
    pub(super) fn arm_pending_panel(&mut self) {
        // a predictions panel steps aside for a suggestion: it is a guess, not an ask
        if self.busy
            || self
                .choices
                .as_ref()
                .is_some_and(|c| !c.predicted && !c.quick)
        {
            return;
        }
        if let Some(text) = self.todos.iter().find_map(|t| match &t.kind {
            TodoKind::Suggest { text } => Some(text.clone()),
            _ => None,
        }) {
            self.choices = Some(Choices {
                question: tr!("建议：{text}" | "Suggestion: {text}"),
                preview: Vec::new(),
                options: vec![
                    ChoiceOption {
                        label: t("接受", "Accept").into(),
                        note: None,
                        act: None,
                    },
                    ChoiceOption {
                        label: t("忽略", "Dismiss").into(),
                        note: None,
                        act: None,
                    },
                ],
                sel: 0,
                suggest: Some(text),
                predicted: false,
                quick: false,
            });
            self.choices_collapsed = false;
        }
    }

    /// Re-open the option panel for an unanswered choice parked in todo.
    pub(super) fn expand_choice(&mut self, idx: usize) {
        if let Some(TodoKind::Choice {
            question,
            preview,
            options,
        }) = self.todos.get(idx).map(|t| t.kind.clone())
        {
            self.choices = Some(Choices {
                question,
                preview,
                options,
                sel: 0,
                suggest: None,
                predicted: false,
                quick: false,
            });
            self.choices_collapsed = false;
            self.todo_manage = false;
            self.todo_buttons.clear();
        }
    }

    /// The model's guess at the next reply shows in the choices panel — the one place,
    /// one look: an open ask gets the guesses as extra rows (a guess that repeats an
    /// option is dropped), otherwise the panel is the guesses.
    ///
    /// A guess with nothing to send — a bare number, most of all — is no guess: facing an
    /// open ask the predictor answers "1", "2", "3", "4" (how the user picks an option), and
    /// as numbered rows those read as options 5-8 of the ask. Number keys already pick.
    pub(super) fn show_predictions(&mut self, options: Vec<String>) {
        let mut kept: Vec<String> = Vec::new();
        for o in options {
            if !markers::option_says_something(&o)
                || kept
                    .iter()
                    .any(|k| markers::option_key(k) == markers::option_key(&o))
            {
                continue;
            }
            kept.push(o);
        }
        if kept.is_empty() {
            return;
        }
        if let Some(c) = self.choices.as_mut() {
            let norm = |x: &str| {
                x.trim()
                    .trim_end_matches(['?', '？', '.', '。', '!', '！'])
                    .trim()
                    .to_lowercase()
            };
            for o in kept {
                if c.options.len() >= 9 {
                    break;
                }
                if !c.options.iter().any(|opt| {
                    norm(&opt.label) == norm(&o)
                        || markers::option_key(&opt.label) == markers::option_key(&o)
                }) {
                    c.options.push(ChoiceOption {
                        label: o,
                        note: None,
                        act: None,
                    });
                }
            }
            return;
        }
        self.choices = Some(Choices {
            question: t(
                "可能的下一句 · 选一条即发送",
                "Likely next replies · picking one sends it",
            )
            .to_string(),
            preview: Vec::new(),
            options: kept
                .into_iter()
                .map(|label| ChoiceOption {
                    label,
                    note: None,
                    act: None,
                })
                .collect(),
            sel: 0,
            suggest: None,
            predicted: true,
            quick: false,
        });
        self.choices_collapsed = false;
    }
}
