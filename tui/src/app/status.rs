use super::*;

impl App {
    /// The discussion status shown in both default and custom status bars.
    pub(super) fn discuss_status_text(&self) -> String {
        if !self.discuss_on {
            return String::new();
        }
        match self
            .discuss_model_before
            .as_deref()
            .filter(|id| *id != self.model)
        {
            Some(back) => format!("✎discuss {} → {back}", self.model),
            None => "✎discuss".to_string(),
        }
    }

    /// The session's cost as the status bar shows it: CNY first (the currency the bill is paid
    /// in), USD in parentheses (the accounting unit), or 未定价/unpriced when the model has no
    /// price table. An unpriced model must never read as ¥0.00 — that is indistinguishable from a
    /// free plan, and the user cannot tell that cost is simply invisible.
    pub(super) fn cost_text(&self) -> String {
        if !self.cost_priced {
            return tr!("未定价" | "unpriced");
        }
        let rate = if self.cny_rate > 0.0 {
            self.cny_rate
        } else {
            6.66
        };
        let cny = self.cost_cny.unwrap_or(self.cost * rate);
        // P0-3 asks for the turn's own cost beside the session total while a round runs. The
        // turn figure only appears when it is meaningful: a running round that has spent
        // something (a fresh round starts at zero, and "本轮 ¥0.00" next to the total would be
        // noise). Idle keeps the session total alone.
        let turn_cny = self.turn_cost_cny.unwrap_or(self.turn_cost_usd * rate);
        if self.busy && turn_cny > 0.0 {
            return tr!(
                "本轮 ¥{turn:.2} / 共 ¥{total:.2}" | "turn ¥{turn:.2} / total ¥{total:.2}",
                turn = turn_cny,
                total = cny
            );
        }
        format!("¥{cny:.2} (${:.4})", self.cost)
    }

    /// Status bar spans fitted to `width`; a custom {placeholder} template replaces the whole bar.
    /// On a narrow terminal the least useful segments go first (ctx, sess, the pinned ▶),
    /// then the model name shortens — work/idle, cost and the ❓ badge always stay.
    pub(super) fn status_spans(&mut self, width: u16) -> Vec<Span<'static>> {
        // while a turn runs, replace the dumb "working" with live numbers: how long
        // it's been and how much has arrived — the "is it stuck?" check at a glance
        let work = self.work_text();
        if let Some(template) = self.statusline.clone() {
            let percent = if self.context_window > 0 {
                self.context_tokens.saturating_mul(100) / self.context_window
            } else {
                0
            };
            let raw = template
                .replace("{model}", &self.model)
                .replace("{mode}", &self.mode)
                .replace("{cost}", &format!("{:.4}", self.cost))
                .replace("{cny}", &self.cost_text())
                .replace("{session}", &self.session)
                .replace(
                    "{tokens}",
                    &Self::token_count(self.context_tokens).to_string(),
                )
                .replace(
                    "{ctx}",
                    &format!(
                        "{}/{}",
                        Self::token_count(self.context_tokens),
                        Self::token_count(self.context_window)
                    ),
                )
                .replace("{pct}", &format!("{percent}%"))
                .replace("{tps}", &self.tps_text())
                .replace("{work}", &work)
                .replace("{swarm}", crate::swarm_summary::cached_summary().trim())
                .replace("{discuss}", &self.discuss_status_text());
            return vec![
                // no badge background here: the emoji alone is the /history shortcut
                Span::styled(self.history_label(), self.theme.style(Tone::Muted)),
                Span::styled(
                    format!(
                        " {} ",
                        clip_to_width(raw.trim(), (width as usize).saturating_sub(2)).trim_end()
                    ),
                    self.theme.style(Tone::Badge),
                ),
            ];
        }
        // (segment, drop order: lower goes first)
        // model and mode live in the input block's info row now
        let mut segs: Vec<(Span<'static>, u8)> = vec![
            // the history emoji leads the bar; it is only a shortcut, so on a narrow
            // screen it goes before the cost, the ❓ badge and the problems count.
            // Muted, not Badge: no background box around the emoji.
            (
                Span::styled(self.history_label(), self.theme.style(Tone::Muted)),
                5,
            ),
            (
                Span::styled(
                    format!(" {} ", self.cost_text()),
                    self.theme.style(Tone::Warning),
                ),
                10,
            ),
            (
                Span::styled(
                    {
                        let summary = crate::swarm_summary::cached_summary();
                        if summary.is_empty() { String::new() } else { summary }
                    },
                    self.theme.style(Tone::Muted),
                ),
                4,
            ),
            (
                Span::styled(
                    format!(
                        " sess {} ",
                        if !self.session_alias.is_empty() {
                            self.session_alias.chars().take(16).collect::<String>()
                        } else if self.session_name.is_empty() {
                            self.session.clone()
                        } else {
                            self.session_name.chars().take(16).collect::<String>()
                        }
                    ),
                    self.theme.style(Tone::Muted),
                ),
                1,
            ),
        ];
        if self.last_tps.is_some() {
            segs.push((
                Span::styled(
                    format!(" {} ", self.tps_text()),
                    self.theme.style(Tone::Muted),
                ),
                3,
            ));
        }
        if self.context_window > 0 {
            let percent = self.context_tokens.saturating_mul(100) / self.context_window;
            segs.push((
                Span::styled(
                    format!(
                        " ctx {}/{} {}% ",
                        Self::token_count(self.context_tokens),
                        Self::token_count(self.context_window),
                        percent
                    ),
                    self.theme.style(self.context_tone()),
                ),
                0,
            ));
        }
        if let Some(p) = self.current_prompt.clone() {
            segs.push((
                Span::styled(format!(" ▶ {p} "), self.theme.style(Tone::Badge)),
                2,
            ));
        }
        if !self.todos.is_empty() {
            segs.push((
                Span::styled(
                    tr!(
                        " {}{}待 /todo " | " {}{} to /todo ",
                        if self.ascii { "?" } else { "❓" },
                        self.todos.len()
                    ),
                    self.theme.style(Tone::Warning),
                ),
                8,
            ));
        }
        // errors and warnings among the language servers' problems; info and hints are
        // in /problems only. The badge starts with ✗/⚠ (ASCII: !/w), which is how the
        // click target and fit_status recognise it
        let (errors, warnings) = self.problem_counts();
        if errors + warnings > 0 {
            let (x, w) = if self.ascii {
                ("!", "w")
            } else {
                ("✗", "⚠")
            };
            let mut text = String::new();
            if errors > 0 {
                text.push_str(&format!(" {x}{errors}"));
            }
            if warnings > 0 {
                text.push_str(&format!(" {w}{warnings}"));
            }
            text.push_str(" /problems ");
            let tone = if errors > 0 {
                Tone::Error
            } else {
                Tone::Warning
            };
            segs.push((Span::styled(text, self.theme.style(tone)), 9));
        }
        if self.focus {
            segs.push((Span::styled(" focus ", self.theme.style(Tone::Badge)), 4));
        }
        if self.goal_text.is_some() {
            segs.push((Span::styled(" ●goal ", self.theme.style(Tone::Badge)), 4));
        }
        // what the session is doing besides answering: plan/flow/discuss each say so
        if self.flow_on {
            let label = if self.flow_model {
                t(" ◆按难度+模型 ", " ◆flow auto model ")
            } else if self.flow_auto {
                t(" ◆按难度 ", " ◆flow auto ")
            } else {
                " ◆flow "
            };
            segs.push((Span::styled(label, self.theme.style(Tone::Badge)), 4));
        }
        if self.discuss_on {
            segs.push((
                Span::styled(
                    format!(" {} ", self.discuss_status_text()),
                    self.theme.style(Tone::Badge),
                ),
                4,
            ));
        }
        if self.vim {
            let mode = if self.vim_command.is_some() {
                "COMMAND"
            } else if self.edit_mode == EditMode::Insert {
                "INSERT"
            } else {
                "NORMAL"
            };
            segs.push((
                Span::styled(format!(" VIM {mode} "), self.theme.style(Tone::Badge)),
                7,
            ));
        }
        Self::fit_status(segs, width as usize)
    }

    /// Drop the lowest-priority segments until the bar fits; shorten the model name and
    /// the pinned prompt before dropping them. Whatever is left is clipped, never wrapped.
    pub(super) fn fit_status(mut segs: Vec<(Span<'static>, u8)>, width: usize) -> Vec<Span<'static>> {
        let total = |segs: &[(Span<'static>, u8)]| -> usize {
            segs.iter().map(|(s, _)| display_width(&s.content)).sum()
        };
        while total(&segs) > width {
            let Some((i, _)) = segs
                .iter()
                .enumerate()
                .min_by_key(|(_, (s, p))| (*p, s.content.len()))
            else {
                break;
            };
            // The cost segment is " ¥8.22 ($1.2345) ": CNY is what the bill is paid in, USD is
            // the accounting unit and the redundant half of the same number. When the fit is
            // about to sacrifice a high-value segment (the problems badge, the cost itself) the
            // redundant half goes first — so a narrow bar keeps both the cost and the badge
            // instead of spending a slot on a second rendering of one figure. Lower-value
            // segments still give way first, and a bar with room keeps both figures.
            if segs[i].1 >= 9 {
                let cost_at = segs.iter().position(|(s, _)| {
                    s.content.contains(" (") && s.content.trim_start().starts_with('¥')
                });
                if let Some(c) = cost_at {
                    let text = segs[c].0.content.trim().to_string();
                    let cny_only = text
                        .split(" (")
                        .next()
                        .unwrap_or(&text)
                        .trim_end()
                        .to_string();
                    let style = segs[c].0.style;
                    segs[c].0 = Span::styled(format!(" {cny_only} "), style);
                    continue;
                }
            }
            let text = segs[i].0.content.trim().to_string();
            // shrink before dropping: pinned prompt → 16, ❓ badge → just the count
            let limit = if text.starts_with('▶') {
                16
            } else if text.starts_with('❓') || text.starts_with('?') {
                4
            } else if matches!(text.chars().next(), Some('✗' | '⚠' | '!' | 'w')) {
                // the problems badge → its first count alone (never a clipped marker).
                // Only shrink when that actually makes it smaller: at " ✗1 " the head is already
                // the whole segment, and looping on an unchanged segment would hang the draw.
                let head = text.split_whitespace().next().unwrap_or("").to_string();
                let short = format!(" {head} ");
                if display_width(&short) < display_width(&text) {
                    let style = segs[i].0.style;
                    segs[i].0 = Span::styled(short, style);
                    continue;
                }
                // already minimal: this segment cannot shrink, so it must be dropped below
                0
            } else if text.chars().next().is_some_and(|c| c == '●') || Self::is_idle(&text) {
                // the work segment (busy dot, or idle):
                // counter first, then the timer — the dot stays to the last
                if Self::is_idle(&text) {
                    4 // never clipped to a stub; dropped whole when out of room
                } else if display_width(&text) > 9 {
                    9
                } else {
                    1
                }
            } else {
                0
            };
            if limit > 0 && display_width(&text) > limit {
                let style = segs[i].0.style;
                let short = clip_to_width(&text, limit);
                segs[i].0 = Span::styled(format!(" {} ", short.trim_end()), style);
                continue;
            }
            if segs.len() == 1 {
                let style = segs[i].0.style;
                segs[i].0 = Span::styled(clip_to_width(&text, width.saturating_sub(2)), style);
                break;
            }
            segs.remove(i);
        }
        segs.into_iter().map(|(s, _)| s).collect()
    }

    /// 42s · 13m22s · 1h30m
    pub(super) fn fmt_elapsed(secs: u64) -> String {
        if secs < 60 {
            format!("{secs}s")
        } else if secs < 3600 {
            format!("{}m{:02}s", secs / 60, secs % 60)
        } else {
            format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60)
        }
    }

    /// a first Ctrl+C is waiting for its second press
    pub(super) fn exit_pending(&self) -> bool {
        self.exit_armed.is_some_and(|t| t.elapsed() < EXIT_WINDOW)
    }

    /// "● 12s · ↓14.0k" while a turn runs, "idle" otherwise. The dot here is always `●`; the
    /// drawing swaps in the breath's shape for the frame (`timed_work_text`).
    /// Lives on the input rule's
    /// left end (and in a custom statusline's {work}); the default status bar no longer carries it.
    /// A foreground tool call is in flight: a ⚙ line still carries its tool id (the result
    /// clears it). Behind an open permission dialog nothing runs yet, so that does not count —
    /// and a /bg process returned long ago, so it never does.
    pub(super) fn tool_in_flight(&self) -> bool {
        self.permission.is_none() && self.lines.iter().any(|l| l.tool_id.is_some())
    }

    /// A turn begins: whatever the last one left of "what arrived" is gone.
    pub(super) fn turn_begun(&mut self) {
        // a turn that died after its first token left its partial on screen with nothing
        // committed (`error` does not clear it, and the transport only resets a stream it
        // retries): the next answer must not be written onto the end of that
        std::mem::take(&mut self.stream);
        std::mem::take(&mut self.thinking);
        self.turn_reply_mark = self.reply_seq;
        self.last_output = None;
        self.last_kind = None;
        self.last_retry = None;
        // the turn the user is about to watch: its rows only grow until the next prompt
        self.open_turn = self.last_prompt();
        self.closed_runs.clear();
    }

    /// Something reached tango from the model: remember what kind, for the work text's phase.
    pub(super) fn output_arrived(&mut self, kind: &'static str) {
        let now = std::time::Instant::now();
        self.last_output = Some(now);
        self.last_kind = Some((kind, now));
    }

    /// The work text with its leading dot shaped for the frame — the breath above. Tests and
    /// anything semantic keep `●`; only the drawing is shaped, so nothing that reads the text
    /// (a statusline template, a test, a log) sees a moving glyph. Off when animations are off,
    /// and untouched when the line has no dot (idle, the exit hint).
    pub(super) fn timed_work_text(&self) -> String {
        let work = self.work_text();
        if !self.busy || !self.animations {
            return work;
        }
        let Some(rest) = work.strip_prefix('●') else {
            return work;
        };
        let set = if self.ascii { &DOT_ASCII } else { &DOT_BREATH };
        let i = ((self.think_frame / DOT_SHAPE_FRAMES) % set.len() as u128) as usize;
        format!("{}{rest}", set[i])
    }

    pub(super) fn work_text(&self) -> String {
        if !self.busy {
            if self.exit_pending() {
                return exit_hint().to_string();
            }
            return Self::idle_text().to_string();
        }
        match self.turn_started {
            Some(t0) => {
                let ms = t0.elapsed().as_millis();
                format!(
                    "● {} · {} · ↓{}",
                    self.phase_text(),
                    Self::fmt_elapsed(ms as u64 / 1000),
                    Self::fmt_tokens(self.turn_chars)
                )
            }
            None => format!("● {}", self.phase_text()),
        }
    }

    /// The idle word in the interface's language (`空闲` / `idle`).
    pub(super) fn idle_text() -> &'static str {
        t("空闲", "idle")
    }

    /// Whether a work text is the idle word — in either language, so a `{work}` a frame
    /// produced before `/language` switched is still recognised as never clipped.
    pub(super) fn is_idle(work: &str) -> bool {
        matches!(work, "idle" | "空闲")
    }

    /// The names of the tools in flight, oldest first, as the ⚙ lines carry them.
    pub(super) fn tools_in_flight(&self) -> Vec<&str> {
        self.lines
            .iter()
            .filter(|l| l.tool_id.is_some())
            .filter_map(|l| {
                l.text
                    .strip_prefix("⚙ ")
                    .and_then(|t| t.split_whitespace().next())
            })
            .collect()
    }

    /// What the turn is doing right now, in order of certainty. Each phase names something the
    /// screen can vouch for — the user's decision is pending, a retry is waiting, a tool is
    /// running, the model is sending a certain kind of output — and only then a timing.
    /// Every word here is the interface's own text, in its language (`/language`); a tool's
    /// name stays as the ⚙ line spells it.
    pub(super) fn phase_text(&self) -> String {
        if self.permission.is_some() {
            return t("等你确认", "waiting for you").to_string();
        }
        let since = self
            .last_output
            .map_or(std::time::Duration::MAX, |t| t.elapsed());
        if let Some((at, attempt, max)) = self.last_retry {
            // no output since the retry was announced: the wait is the backoff
            if self.last_output.is_none_or(|t| t < at) {
                return tr!("重试 {attempt}/{max}" | "retrying {attempt}/{max}");
            }
        }
        let tools = self.tools_in_flight();
        // the model's output outranks a running tool (same order as the band)
        if since < std::time::Duration::from_millis(500) {
            return match self.last_kind.map(|(k, _)| k) {
                Some("thinking") => t("思考中", "thinking").to_string(),
                Some("text") => t("回复中", "responding").to_string(),
                Some("tool_call") => {
                    // no ⚙ line yet: "?" is the name that reads as the generic word
                    let name = tools.last().copied().unwrap_or("?");
                    let tool = Self::tool_label(name);
                    tr!("调用 {tool}" | "calling {tool}")
                }
                _ => t("处理中", "working").to_string(),
            };
        }
        if !tools.is_empty() {
            let tools = Self::tools_label(&tools);
            return tr!("运行 {tools}" | "running {tools}");
        }
        if self.last_output.is_none() {
            return t("连接中", "connecting").to_string();
        }
        if since >= std::time::Duration::from_secs(10) {
            let secs = since.as_secs();
            return tr!("{secs}秒无输出" | "silent {secs}s");
        }
        t("等待中", "waiting").to_string()
    }

    /// A tool as the work text names it: its own name in lowercase (as the ⚙ line shows it),
    /// an MCP call as `server.tool`, `task` as the sub-agent it is. The name is the tool's,
    /// not translated; only tango's own words for it are.
    pub(super) fn tool_label(name: &str) -> String {
        if let Some(rest) = name.strip_prefix("mcp__") {
            return rest.replace("__", ".");
        }
        match name {
            "task" => t("子代理", "sub-agent").to_string(),
            "" | "?" => t("工具", "tool").to_string(),
            other => other.to_string(),
        }
    }

    /// Several tools in flight: the newest by name, then how many more.
    pub(super) fn tools_label(tools: &[&str]) -> String {
        let mut s = Self::tool_label(tools.last().copied().unwrap_or("tool"));
        if tools.len() > 1 {
            s.push_str(&format!(" +{}", tools.len() - 1));
        }
        s
    }

    /// The input box's rounded corners: the rule is the box's top edge and the block's last
    /// row its bottom one, so the first and last cell of the line become ╭ / ╮ when they are
    /// the `─` of the border (never content — the layout always leaves a dash at each end).
    /// Widths are untouched, one glyph for one; the corners are frame-styled even when the
    /// dash they replace belonged to a brighter run (a cyan ╮ would read as state).
    pub(super) fn round_corners(line: &mut Line<'static>, edge: Style) {
        if let Some(first) = line.spans.first_mut() {
            let mut chars = first.content.chars();
            if chars.next() == Some('─') {
                first.content = chars.collect::<String>().into();
                line.spans.insert(0, Span::styled("╭", edge));
            }
        }
        for i in (0..line.spans.len()).rev() {
            if line.spans[i].content.is_empty() {
                continue;
            }
            let mut chars: Vec<char> = line.spans[i].content.chars().collect();
            if chars.last() == Some(&'─') {
                chars.pop();
                line.spans[i].content = chars.into_iter().collect::<String>().into();
                line.spans.insert(i + 1, Span::styled("╮", edge));
            }
            break;
        }
    }

    /// The input rule: work state on the left, a rotating tip on the right, dashes between.
    /// Too narrow for both → the tip goes; narrower still → the work text sheds the counter,
    /// then the timer, keeping the dot. `anim` (busy only) is the
    /// sweep's (head, stalled): the leading ● stays steady, the dashes carry the cyan band,
    /// and a stalled turn greys the dot and freezes the band out.
    pub(super) fn rule_line(
        work: &str,
        right: Vec<Span<'static>>,
        width: usize,
        dash: Style,
        live: Style,
        anim: Option<(u64, Band)>,
    ) -> Line<'static> {
        let mut work = work.to_string();
        let mut right = right;
        let right_w = |r: &[Span]| {
            r.iter()
                .map(|s| display_width(s.content.as_ref()))
                .sum::<usize>()
        };
        let room = width.saturating_sub(4); // "─ " left, " ─" right
        loop {
            let need = display_width(&work) + right_w(&right);
            if need <= room || (right.is_empty() && display_width(&work) <= room) {
                break;
            }
            if !right.is_empty() {
                right.clear(); // the tip/labels go before the work text shrinks
            } else if let Some((head, _)) = work.rsplit_once(" · ") {
                work = head.to_string();
            } else if let Some((dancer, _)) = work.split_once(' ') {
                work = dancer.to_string();
            } else {
                break;
            }
        }
        let Some((head, band)) = anim else {
            let left = format!("─ {work} ");
            let fill = width.saturating_sub(display_width(&left) + right_w(&right));
            let mut spans = vec![
                Span::styled(left, live),
                Span::styled("─".repeat(fill), dash),
            ];
            spans.extend(right);
            return Line::from(spans);
        };
        let mut spans = vec![Span::styled("─ ", dash)];
        let stalled = band == Band::Stalled;
        // the dot is whichever shape the caller shaped it into (the breath), or a plain ●
        let rest =
            match work.strip_prefix(|c: char| DOT_BREATH.contains(&c) || DOT_ASCII.contains(&c)) {
                Some(rest) => {
                    let glyph = work.chars().next().unwrap_or('●');
                    // steady colour while working; greys out with the rest on a stall
                    let dot = if stalled {
                        dash
                    } else {
                        live.add_modifier(ratatui::style::Modifier::BOLD)
                    };
                    spans.push(Span::styled(glyph.to_string(), dot));
                    rest.to_string()
                }
                None => work.clone(),
            };
        spans.push(Span::styled(
            format!("{rest} "),
            if stalled { dash } else { live },
        ));
        let used = 2 + display_width(&work) + 1;
        let fill = width.saturating_sub(used + right_w(&right));
        // the dashes, cell by cell where the band lights them, merged runs elsewhere
        let mut run = 0usize;
        for x in 0..fill {
            match sweep_color(x, head, fill, band) {
                Some(c) => {
                    if run > 0 {
                        spans.push(Span::styled("─".repeat(run), dash));
                        run = 0;
                    }
                    spans.push(Span::styled("─", dash.fg(c)));
                }
                None => run += 1,
            }
        }
        if run > 0 {
            spans.push(Span::styled("─".repeat(run), dash));
        }
        spans.extend(right);
        Line::from(spans)
    }

    /// The working dot, dancing: a couple swaying and dipping the tango, one frame
    /// once per heartbeat tick off the turn clock, so every step is actually drawn.
    /// Every frame is 3 columns wide so the rest of the status bar never shifts.
    /// The working figure, dancing the tango in braille: a 6×4-dot stick
    /// figure — head, torso, swinging arms, stepping legs — one pose per
    /// 120ms animation frame (the busy heartbeat), eight poses to a full
    /// sway. Every frame is 3 cells wide so the rest of the line never shifts.
    pub(super) fn tango_frame(ms: u128) -> String {
        const POSES: [&[(u8, u8)]; 8] = [
            &[
                (2, 0),
                (3, 0),
                (2, 1),
                (3, 1),
                (2, 2),
                (3, 2),
                (1, 0),
                (4, 0),
                (1, 3),
                (4, 3),
            ], // arms up, legs apart
            &[
                (2, 0),
                (3, 0),
                (2, 1),
                (3, 1),
                (2, 2),
                (3, 2),
                (1, 2),
                (4, 2),
                (2, 3),
                (3, 3),
            ], // arms down, feet together
            &[
                (2, 0),
                (3, 0),
                (2, 1),
                (3, 1),
                (2, 2),
                (3, 2),
                (0, 0),
                (4, 2),
                (1, 3),
                (3, 3),
            ], // lean left
            &[
                (2, 0),
                (3, 0),
                (2, 1),
                (3, 1),
                (2, 2),
                (3, 2),
                (1, 1),
                (4, 1),
                (2, 3),
                (3, 3),
            ], // arms mid
            &[
                (2, 0),
                (3, 0),
                (2, 1),
                (3, 1),
                (2, 2),
                (3, 2),
                (1, 0),
                (4, 0),
                (1, 3),
                (4, 3),
            ], // arms up, legs apart
            &[
                (2, 0),
                (3, 0),
                (2, 1),
                (3, 1),
                (2, 2),
                (3, 2),
                (1, 2),
                (4, 2),
                (2, 3),
                (3, 3),
            ], // arms down, feet together
            &[
                (2, 0),
                (3, 0),
                (2, 1),
                (3, 1),
                (2, 2),
                (3, 2),
                (5, 0),
                (1, 2),
                (4, 3),
                (2, 3),
            ], // lean right
            &[
                (2, 0),
                (3, 0),
                (2, 1),
                (3, 1),
                (2, 2),
                (3, 2),
                (1, 1),
                (4, 1),
                (2, 3),
                (3, 3),
            ], // arms mid
        ];
        Self::braille_fig(POSES[((ms / 120) % POSES.len() as u128) as usize])
    }

    /// Render dot coordinates on a 6×4 canvas as three braille cells
    /// (2×4 dots each: dot1..8 bits of U+2800).
    pub(super) fn braille_fig(dots: &[(u8, u8)]) -> String {
        const BIT: [[u16; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];
        let mut cells = [0u16; 3];
        for &(x, y) in dots {
            if let (c @ 0..=2, y @ 0..=3) = (x / 2, y) {
                cells[c as usize] |= BIT[(x % 2) as usize][y as usize];
            }
        }
        cells
            .iter()
            .map(|&m| char::from_u32(0x2800 + m as u32).unwrap())
            .collect()
    }

    pub(super) fn now_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    /// Width of the "tango" wordmark in block letters (letters + the spaces between them).
    pub(super) const WORDMARK_W: usize = 26;

    /// The wordmark's 5 rows, centered in `chat_w`: styled lines for drawing, and
    /// the same rows as plain text padded to the chat width (so the chat's wrapper
    /// never re-wraps or re-centers them) for the row bookkeeping.
    pub(super) fn wordmark_lines(&self, chat_w: usize) -> (Vec<Line<'static>>, Vec<String>) {
        const W: usize = App::WORDMARK_W;
        const FONT: [&[&str; 5]; 5] = [
            // t
            &["█████", "  █  ", "  █  ", "  █  ", "  █  "],
            // a
            &[" ██ ", "█  █", "████", "█  █", "█  █"],
            // n
            &["█  █", "██ █", "█ ██", "█  █", "█  █"],
            // g
            &["███ ", "█   ", "█ ██", "█  █", "███ "],
            // o
            &[" ███ ", "█   █", "█   █", "█   █", " ███ "],
        ];
        const GRAD: [(u8, u8, u8); 5] = [
            (140, 235, 250),
            (110, 215, 240),
            (80, 190, 225),
            (55, 160, 205),
            (35, 125, 180),
        ];
        const TWINKLE: [f32; 5] = [0.68, 0.82, 0.95, 1.08, 1.18];
        // animations off: a fixed twinkle phase and a still dancer
        let t = if self.animations { Self::now_secs() } else { 0 };
        let tick = (t % 60) as u128;
        let truecolor = supports_truecolor();
        let theme_k = if self.theme.light { 0.8 } else { 1.0 };
        let mut lines: Vec<Line> = Vec::new();
        for r in 0..5 {
            // centering margin first, then a single space between letters
            let mut spans: Vec<Span> = vec![Span::raw(" ".repeat(chat_w.saturating_sub(W) / 2))];
            let mut col = 0usize; // global wordmark column, drives the twinkle
            for (li, letter) in FONT.iter().enumerate() {
                if li > 0 {
                    spans.push(Span::raw(" "));
                }
                for c in letter[r].chars() {
                    if c == '█' {
                        let style = if truecolor {
                            // grok's logo shimmer formula over the row gradient
                            let idx =
                                ((col as u128 * 7 + tick * 3 + col as u128 * tick) % 5) as usize;
                            let k = TWINKLE[idx] * theme_k;
                            let (cr, cg, cb) = GRAD[r];
                            Style::default().fg(Color::Rgb(
                                (cr as f32 * k).min(255.0) as u8,
                                (cg as f32 * k).min(255.0) as u8,
                                (cb as f32 * k).min(255.0) as u8,
                            ))
                        } else {
                            Style::default().fg(Color::Cyan)
                        };
                        spans.push(Span::styled("█", style));
                    } else {
                        spans.push(Span::raw(" "));
                    }
                    col += 1;
                }
            }
            lines.push(Line::from(spans));
        }
        let mut plain: Vec<String> = Vec::new();
        for line in &lines {
            let mut text = String::new();
            for sp in &line.spans {
                text.push_str(sp.content.as_ref());
            }
            plain.push(format!(
                "{text}{}",
                " ".repeat(chat_w.saturating_sub(display_width(&text)))
            ));
        }
        (lines, plain)
    }

    /// The empty-session splash: a "tango" wordmark in 5×5 block letters —
    /// per-row cyan gradient with grok's star twinkle on top (each cell steps
    /// a 5-brightness palette by (i*7 + t*3 + i*t) % 5) — over a slowly posing
    /// braille dancer and a hint line. None once any conversation content
    /// exists, while a stream runs, or when the terminal is too narrow/short.
    pub(super) fn splash_lines(&self, chat_w: usize, chat_h: usize) -> Option<Vec<Line<'static>>> {
        const W: usize = App::WORDMARK_W;
        if chat_w < W + 4
            || chat_h < 9
            || !self.stream.is_empty()
            || self
                .lines
                .iter()
                .any(|l| !l.notice && !l.text.starts_with("tango serve"))
        {
            return None;
        }
        let (lines, _) = self.wordmark_lines(chat_w);
        let mut lines: Vec<Line> = lines;
        let mut block_h = 5;
        // the dancer's pose follows the same clock as the twinkle (still when animations are off)
        let tick = if self.animations { Self::now_secs() } else { 0 };
        block_h += 3; // dancer row + blank + hint
        let center = |w: usize, text: &str| {
            format!(
                "{}{}",
                " ".repeat((w.saturating_sub(display_width(text))) / 2),
                text
            )
        };
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            center(chat_w, &Self::tango_frame(((tick % 8) as u128) * 120)),
            self.theme.style(Tone::User),
        )));
        lines.push(Line::from(Span::styled(
            center(
                chat_w,
                t(
                    "输入问题开始 · /help 查看命令",
                    "Type a question to start · /help lists the commands",
                ),
            ),
            self.theme.style(Tone::Muted),
        )));
        // startup notices (e.g. the same-cwd concurrency warning) sit under the hint,
        // wrapped narrower than the chat and centered row by row
        let notices: Vec<&ChatLine> = self.lines.iter().filter(|l| l.notice).collect();
        if !notices.is_empty() {
            let texts: Vec<String> = notices.iter().map(|l| l.text.clone()).collect();
            let rows = wrap_chat_rows(&texts, chat_w.saturating_sub(4).min(72));
            // too tall to fit beside the wordmark: fall back to the plain chat so
            // the notice is never hidden
            if block_h + 1 + rows.len() > chat_h {
                return None;
            }
            lines.push(Line::from(""));
            block_h += 1 + rows.len();
            for row in rows {
                lines.push(Line::from(Span::styled(
                    center(chat_w, row.text.trim_end()),
                    self.theme.style(notices[row.line].tone),
                )));
            }
        }
        let mut out: Vec<Line> = vec![Line::from(""); chat_h.saturating_sub(block_h) / 2];
        out.extend(lines);
        Some(out)
    }

    /// 500 · 14.0k · 1.5M
    pub(super) fn fmt_tokens(n: u64) -> String {
        if n < 1000 {
            format!("{n}")
        } else if n < 1_000_000 {
            format!("{:.1}k", n as f64 / 1000.0)
        } else {
            format!("{:.1}M", n as f64 / 1_000_000.0)
        }
    }

    /// The tip showing right now: pool member rotating every 20s of the turn.
    pub(super) fn tip_for(elapsed_secs: u64) -> &'static str {
        let (zh, en) = TIPS[((elapsed_secs / 20) as usize) % TIPS.len()];
        t(zh, en)
    }

    /// Printed to the plain terminal after the TUI tears down: how to get back.
    /// None when serve never handshook (no session to resume).
    /// Quit and come back with a fresh TUI and serve. A session nothing was said in yet is not
    /// resumed: serve deletes its file when it closes, so the fresh TUI would hunt for one that
    /// is gone and die with "no session matches". It opens a new session instead (same model,
    /// same mode); one that holds anything is resumed as before.
    /// `tango restart` from outside (another terminal, a script): a request named for this
    /// session restarts it the way `/restart` does — once no turn runs, so work in progress is
    /// never cut off. A viewer or a half-open dialog waits for the next tick.
    pub(super) fn poll_restart_request(&mut self) {
        if self.restart.is_some()
            || self.quit
            || self.busy
            || self.viewer.is_some()
            || self.session_full.is_empty()
        {
            return;
        }
        if !tango_core::restart::requested(&self.session_full) {
            return;
        }
        tango_core::restart::clear(&self.session_full);
        self.push(
            t(
                "↻ 收到重启请求 · 正在重载（会话保留）",
                "↻ restart requested · reloading (the session is kept)",
            ),
            Tone::Muted,
        );
        self.request_restart();
    }

    pub(super) fn request_restart(&mut self) {
        self.restart = Some(RestartRequest {
            resume: (self.session_holds_content || self.prompt_sent)
                .then(|| self.session_full.clone()),
            mode: self.mode.clone(),
            plan: self.plan_mode,
        });
        self.quit = true;
    }

    pub fn exit_note(&self) -> Option<String> {
        if self.session_full.is_empty() {
            return None;
        }
        match self.discard_on_exit {
            Some("purge") => None,
            Some("trash") => Some(tr!(
                "session {} · 已移入回收站 · 恢复：tango sessions restore --last"
                    | "session {} · moved to the recycle bin · restore: tango sessions restore --last",
                self.session_full
            )),
            _ => Some(tr!(
                "session {} · 恢复：tango --resume {}"
                    | "session {} · to resume: tango --resume {}",
                self.session_full,
                short_session(&self.session_full)
            )),
        }
    }

    pub(super) fn mode_color(&self) -> Color {
        self.theme.mode_color(&self.mode, self.plan_mode)
    }

    /// The label the input block shows for the current mode: `plan` overrides.
    pub(super) fn mode_label(&self) -> String {
        if self.plan_mode {
            "plan".into()
        } else {
            self.mode.clone()
        }
    }

    /// the level in use belongs to the current model: keep it for when the model comes back
    pub(super) fn remember_effort(&mut self) {
        if self.model.is_empty() {
            return;
        }
        if self.effort == "off" {
            self.effort_memory.remove(&self.model);
        } else {
            self.effort_memory
                .insert(self.model.clone(), self.effort.clone());
        }
    }

    /// `ask · claude-opus-5-5 apikeyfan · effort max` — mode in its accent, model and level
    /// bright, provider dim. Narrow widths drop the level, then the provider, then clip the model.

    /// Footer under the input block: `~/dir:branch` on the left (dim), key hints on the right.
    pub(super) fn place_string(&self) -> String {
        let home = std::env::var("HOME").unwrap_or_default();
        let dir = self
            .serve_cwd
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let dir = match dir.strip_prefix(&home) {
            Some(rest) if !home.is_empty() => format!("~{rest}"),
            _ => dir,
        };
        if self.serve_branch.is_empty() {
            dir
        } else {
            format!("{dir}:{}", self.serve_branch)
        }
    }

    /// The footer's right end: the current mode and model as clickable buttons (they moved
    /// here from the input box's old info row). Returns the spans plus the mode width and the
    /// total width so draw() can lay out their hit rects; the buttons keep priority over place.
    pub(super) fn mode_model_spans(&self, room: usize) -> (Vec<Span<'static>>, Vec<(u8, usize)>, usize) {
        let (provider, name) = match self.model.split_once('/') {
            Some((p, n)) => (p.to_string(), n.to_string()),
            None => (String::new(), self.model.clone()),
        };
        let mode = self.mode_label();
        let mut spans: Vec<Span<'static>> = Vec::new();
        // tags: 0 mode, 1 model, 2 reasoning level, 3 separator — draw() turns them into rects
        let mut segs: Vec<(u8, usize)> = Vec::new();
        let mut total = 0usize;
        let sep = |spans: &mut Vec<Span<'static>>,
                   segs: &mut Vec<(u8, usize)>,
                   total: &mut usize,
                   room: usize| {
            if *total > 0 && *total + 3 <= room {
                spans.push(Span::styled(
                    " · ".to_string(),
                    self.theme.style(Tone::Muted),
                ));
                segs.push((3, 3));
                *total += 3;
            }
        };
        let mode_w = display_width(&mode).min(room);
        if !mode.is_empty() {
            spans.push(Span::styled(
                clip_to_width(&mode, mode_w).trim_end().to_string(),
                Style::default().fg(self.mode_color()),
            ));
            segs.push((0, mode_w));
            total += mode_w;
        }
        if !name.is_empty() {
            sep(&mut spans, &mut segs, &mut total, room);
            let flash = self
                .model_flash_until
                .is_some_and(|t| t > std::time::Instant::now());
            let away = !self.model_home.is_empty() && self.model != self.model_home;
            let name_style = self.theme.style(if flash || away {
                Tone::Warning
            } else {
                Tone::Text
            });
            let shown = if flash { format!("↯ {name}") } else { name };
            let left = room.saturating_sub(total);
            let full = display_width(&shown) + 1 + display_width(&provider);
            if !provider.is_empty() && full <= left {
                let nw = display_width(&shown);
                spans.push(Span::styled(shown, name_style));
                segs.push((1, nw));
                spans.push(Span::styled(
                    format!(" {provider}"),
                    self.theme.style(Tone::Muted),
                ));
                segs.push((1, 1 + display_width(&provider)));
                total += full;
            } else {
                let n = clip_to_width(&shown, left).trim_end().to_string();
                let w = display_width(&n);
                spans.push(Span::styled(n, name_style));
                segs.push((1, w));
                total += w;
            }
            if let Some(g) = &self.model_group {
                let piece = format!(" · {g}");
                let gw = display_width(&piece);
                if total + gw <= room {
                    spans.push(Span::styled(piece, self.theme.style(Tone::Muted)));
                    segs.push((1, gw));
                    total += gw;
                }
            }
        }
        // the level alone is its own button — no `effort` word on screen
        if self.effort != "off" && !self.effort.is_empty() {
            sep(&mut spans, &mut segs, &mut total, room);
            let left = room.saturating_sub(total);
            let w = display_width(&self.effort).min(left);
            if w > 0 {
                spans.push(Span::styled(
                    clip_to_width(&self.effort, w).trim_end().to_string(),
                    self.theme.style(Tone::Text),
                ));
                segs.push((2, w));
                total += w;
            }
        }
        (spans, segs, total)
    }

    /// plain text of the status bar (tests and /statusline preview)
    /// Tests read the status bar through it; draw() renders the segments directly.
    #[cfg(test)]
    pub(super) fn status_segments_text(&mut self) -> String {
        self.status_segments_text_at(200)
    }

    /// the chat line the top row of the view shows (after a draw)
    #[cfg(test)]
    pub(super) fn top_row_line(&self) -> usize {
        let chat_h = self.chat_area.height as usize;
        let offset = self
            .chat_rows
            .len()
            .saturating_sub(chat_h + self.scroll_back);
        self.chat_rows[offset].line
    }

    /// the same at a given width (the narrow-screen tests)
    #[cfg(test)]
    pub(super) fn status_segments_text_at(&mut self, width: u16) -> String {
        self.status_spans(width)
            .iter()
            .map(|s| s.content.to_string())
            .collect::<Vec<_>>()
            .join("")
    }
}
