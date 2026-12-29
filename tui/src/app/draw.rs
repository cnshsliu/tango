use super::*;

impl App {
    pub fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        self.hint_buttons.clear();
        // the choices panel re-adds its rows when it draws; a closed or collapsed panel
        // must not leave stale hit rects over the chat (they ate clicks meant for it)
        self.choice_rows.clear();
        self.rule_label_areas.clear();
        self.todos_fold_area = Rect::default();
        self.modal_rect = None;
        // short terminals give the rows to the conversation: no wordmark in the chat
        self.chat_roomy = area.height >= 20;
        let input_h = self.input_height(area.width);
        // the choices panel takes a real layout row — the chat scrolls up to make
        // room instead of being covered (the text under it stays reachable)
        // jump-to-bottom pill: its own row above the input, never over the chat or the
        // status bar; the chat shrinks by one so nothing gets covered
        let jump_h = u16::from(self.scroll_back > 0);
        // the permission request is the most urgent thing the box can hold: when it is up it
        // takes the rule, and the picker / choices panels fall back to their own framed look
        // the masked secret prompt outranks everything else in the box
        let secret_h = self.secret_panel_height(area.width);
        let perm_h = self.perm_panel_height(area.width, area.height);
        let ack_h = if secret_h == 0 && perm_h == 0 {
            self.ack_panel_height()
        } else {
            0
        };
        // the queue manager is the lowest claimant of the box's rule: when a permission
        // request, the full-access card, a picker or a pending question wants it, the queue
        // collapses back to its line above rather than drawing a second frame beside them
        if self.queue_manage
            && (secret_h > 0 || perm_h > 0 || ack_h > 0 || self.picker.is_some() || self.choices_pending())
        {
            self.queue_manage = false;
            self.queue_buttons.clear();
        }
        // the queue's one information row, above the input; the standing to-do panel
        // (/todo show) likewise, and the choices panel is the top of the input box itself
        let queue_h = self.queue_panel_height(area.height);
        let todo_h = self.todo_panel_height(area.height);
        // running background work stays visible above the input, even while the turn runs;
        // the full list/actions remain in the Background Center inside the box
        let bg_run_h = self.background_running_panel_height(area.height);
        let manage_h = if secret_h == 0 && perm_h == 0 && ack_h == 0 {
            self.manage_height(area.height)
        } else {
            0
        };
        let pick_h = if secret_h == 0 && perm_h == 0 && ack_h == 0 && manage_h == 0 {
            self.picker_metrics(area.width, area.height)
                .map(|m| m.4)
                .unwrap_or(0)
        } else {
            0
        };
        // the input's own note sits on the input's top edge, under the queue
        let note_h = self.input_note_height(area.height, area.width);
        // `~/dir:branch` + key hints under the block, when the terminal can spare a row
        let footer_h = u16::from(area.height >= 24);
        // the choices panel: as tall as its rows, within what the screen can spare (the
        // chat keeps 3 rows; input, footer, status and the other panels keep theirs)
        let panel_h = self.choices_panel_height(
            area.width,
            area.height,
            area.height.saturating_sub(
                input_h
                    + footer_h
                    + jump_h
                    + queue_h
                    + note_h
                    + secret_h
                    + perm_h
                    + ack_h
                    + manage_h
                    + pick_h
                    + bg_run_h
                    + 3
                    + 1,
            ),
            secret_h > 0 || perm_h > 0 || ack_h > 0 || manage_h > 0 || pick_h > 0,
        );
        let chat_h = self.chat_height(area, input_h).saturating_sub(
            panel_h as usize
                + pick_h as usize
                + manage_h as usize
                + ack_h as usize
                + secret_h as usize
                + perm_h as usize
                + todo_h as usize
                + bg_run_h as usize
                + jump_h as usize
                + queue_h as usize
                + note_h as usize
                + footer_h as usize,
        );
        let [
            chat_a,
            jump_a,
            queue_a,
            note_a,
            todo_a,
            bg_run_a,
            secret_a,
            perm_a,
            ack_a,
            manage_a,
            pick_a,
            panel_a,
            input_a,
            footer_a,
            status_a,
        ] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(jump_h),
            Constraint::Length(queue_h),
            Constraint::Length(note_h),
            Constraint::Length(todo_h),
            Constraint::Length(bg_run_h),
            Constraint::Length(secret_h),
            Constraint::Length(perm_h),
            Constraint::Length(ack_h),
            Constraint::Length(manage_h),
            Constraint::Length(pick_h),
            Constraint::Length(panel_h),
            Constraint::Length(input_h),
            Constraint::Length(footer_h),
            Constraint::Length(1),
        ])
        .areas(area);
        self.queue_area = queue_a;
        self.manage_area = manage_a;
        self.note_area = note_a;
        self.perm_area = perm_a;
        self.ack_area = ack_a;
        if secret_h > 0 {
            if let Some((_, _, body, inner_w)) = self.secret_view(area.width) {
                let inner = Rect {
                    x: INPUT_X,
                    y: secret_a.y + 1,
                    width: (inner_w as u16).max(2),
                    height: secret_h.saturating_sub(1),
                };
                self.input_spines(
                    f,
                    Rect {
                        x: 0,
                        y: inner.y,
                        width: area.width,
                        height: inner.height,
                    },
                );
                f.render_widget(Paragraph::new(body), inner);
            }
        }
        if perm_h > 0 {
            // inside the box: the rule (drawn with the input below) carries the title and
            // y/n/esc; the body sits between the box's spines, like the choices rows
            if let Some((_, _, body, keys, inner_w)) = self.perm_view(area.width, area.height) {
                self.perm_wrap_w = inner_w;
                let inner = Rect {
                    x: INPUT_X,
                    y: perm_a.y + 1,
                    width: (inner_w as u16).max(2),
                    height: perm_h,
                };
                self.input_spines(
                    f,
                    Rect {
                        x: 0,
                        y: inner.y,
                        width: area.width,
                        height: perm_h,
                    },
                );
                let keep = body.len();
                f.render_widget(
                    Paragraph::new(body),
                    Rect {
                        x: inner.x,
                        y: inner.y,
                        width: inner.width,
                        height: keep as u16,
                    },
                );
                // the other keys (a / g / c, the scroll note) are rows of their own, and a
                // click on one is the same as pressing it
                for (i, k) in keys.iter().enumerate() {
                    let at = Rect {
                        x: inner.x,
                        y: inner.y + keep as u16 + i as u16,
                        width: inner.width,
                        height: 1,
                    };
                    let found = crate::dialog::draw_hint_row(f, k, at, self.theme);
                    self.hint_buttons.extend(found);
                }
            }
        }
        if note_h > 0
            && let Some(note) = &self.input_note
        {
            let title = tr!("关于模型组 · Esc 关闭 · PgUp/PgDn 滚动"
                | "About model groups · Esc closes · PgUp/PgDn scroll");
            let inner = crate::dialog::render_dialog_plain(f, note_a, &title, self.theme);
            let rows: Vec<Line> = note
                .rows
                .iter()
                .skip(note.scroll)
                .take(inner.height as usize)
                .map(|r| Line::styled(r.clone(), self.theme.style(Tone::Text)))
                .collect();
            f.render_widget(Paragraph::new(rows), inner);
        }
        self.mode_area = Rect::default();
        self.model_area = Rect::default();
        self.effort_area = Rect::default();
        if footer_h > 0 {
            let width = footer_a.width as usize;
            // the mode/model buttons keep priority; the place clips to whatever is left
            let (right, segs, total_w) = self.mode_model_spans(width);
            let place_room = width.saturating_sub(total_w);
            let place = clip_to_width(&self.place_string(), place_room);
            let pad = place_room.saturating_sub(display_width(&place));
            let mut spans = vec![
                Span::styled(place, self.theme.style(Tone::Muted)),
                Span::raw(" ".repeat(pad)),
            ];
            spans.extend(right);
            f.render_widget(Paragraph::new(Line::from(spans)), footer_a);
            let mut x = place_room;
            let mut k = 0;
            while k < segs.len() {
                let (tag, w) = segs[k];
                if tag == 3 {
                    x += w;
                    k += 1;
                    continue;
                }
                let mut ww = w;
                let mut j = k + 1;
                while j < segs.len() && segs[j].0 == tag {
                    ww += segs[j].1;
                    j += 1;
                }
                let r = Rect {
                    x: footer_a.x + x as u16,
                    y: footer_a.y,
                    width: ww as u16,
                    height: 1,
                };
                match tag {
                    0 => self.mode_area = r,
                    1 => self.model_area = r,
                    _ => self.effort_area = r,
                }
                x += ww;
                k = j;
            }
        }

        self.chat_area = chat_a;
        // set before the rows are built: chat_lines() sizes the kept wordmark with it
        self.chat_inner_w = chat_a.width;
        self.input_area = input_a;

        // status bar
        let spans = self.status_spans(status_a.width);
        // the " sess … " span is clickable (copies the full id): find it and its offset
        self.session_id_area = Rect::default();
        if !self.session_full.is_empty() {
            let mut x = 0u16;
            for sp in &spans {
                let w = display_width(sp.content.as_ref()) as u16;
                if sp.content.starts_with(" sess ") {
                    self.session_id_area = Rect {
                        x: status_a.x + x,
                        y: status_a.y,
                        width: w,
                        height: 1,
                    };
                    break;
                }
                x = x.saturating_add(w);
            }
        }
        self.problems_area = Rect::default();
        self.history_area = Rect::default();
        {
            let mut x = 0u16;
            for sp in &spans {
                let w = display_width(sp.content.as_ref()) as u16;
                let rect = Rect {
                    x: status_a.x + x,
                    y: status_a.y,
                    width: w,
                    height: 1,
                };
                // the history emoji is the first span, whatever the bar's template
                if x == 0 {
                    self.history_area = rect;
                }
                if matches!(
                    sp.content.trim_start().chars().next(),
                    Some('✗' | '⚠' | '!' | 'w')
                ) {
                    self.problems_area = rect;
                }
                x = x.saturating_add(w);
            }
        }
        f.render_widget(Paragraph::new(Line::from(spans)), status_a);

        if !self.busy {
            // an interrupted/abandoned turn must not leave a gear spinning forever
            self.running_tools.clear();
            self.tool_args.clear();
        }
        self.think_frame = if cfg!(test) {
            0 // deterministic colors; the wave math is unit-tested separately
        } else {
            std::time::Instant::now()
                .duration_since(*THINK_EPOCH)
                .as_millis()
                / THINK_FRAME_MS
        };
        // chat with bottom-anchored scrolling (scroll_back=0 follows the newest line).
        // We own the wrap (wrap_chat_rows) so every terminal row maps back to an exact
        // (source line, char range) — character-exact mouse selection and click targets.
        let inner_w = chat_a.width as usize;
        let chat_lines = self.chat_lines();
        let mut texts: Vec<String> = chat_lines.iter().map(|l| l.text.clone()).collect();
        if !self.stream.is_empty() {
            // live assistant text (not committed yet) hangs off the last line, markdown stripped
            let (stream_text, _) = take_links(&self.stream.replace("**", "").replace('`', ""));
            texts.push(stream_text);
        }
        let tones: Vec<Tone> = chat_lines.iter().map(|l| l.tone).collect();
        let user_flags: Vec<bool> = tones.iter().map(|t| *t == Tone::User).collect();
        let think_flags: Vec<bool> = tones.iter().map(|t| *t == Tone::Thinking).collect();
        let wordmark_flags: Vec<bool> = chat_lines.iter().map(|l| l.wordmark).collect();
        let gear_running: Vec<bool> = chat_lines
            .iter()
            .map(|l| {
                l.tool_id
                    .as_deref()
                    .is_some_and(|id| self.running_tools.contains(id))
            })
            .collect();
        let mut all_rows = wrap_chat_rows_mixed(
            &texts,
            inner_w,
            &user_flags,
            &think_flags,
            &wordmark_flags,
            self.user_bubble,
        );
        layout_user_bubbles(&mut all_rows, &user_flags, inner_w, self.user_bubble);
        // inline sub-agent logs: each open task's window sits right under its ⚙ row,
        // inside the chat flow, so it scrolls with the conversation and makes room for itself
        self.task_log_areas.clear();
        let mut panel_ranges: Vec<(String, usize, usize)> = Vec::new();
        // the default window is the strip (three content rows); an expanded one takes what
        // the terminal can spare — half its height, and never more than TASK_LOG_MAX
        for key in self.task_log_open.clone() {
            let want = if self.task_log_expanded(&key) {
                (chat_h / 2).clamp(TASK_LOG_MIN, TASK_LOG_MAX.min(chat_h.saturating_sub(2)))
            } else {
                TASK_LOG_LINES
            };
            let panel_window = want.min(chat_h.saturating_sub(2).max(TASK_LOG_MIN));
            let Some(li) = chat_lines
                .iter()
                .position(|l| l.task_id.as_deref() == Some(key.as_str()))
            else {
                continue;
            };
            let Some(at) = all_rows
                .iter()
                .rposition(|r| r.line == li && r.panel.is_none())
            else {
                continue;
            };
            let rows = self.task_log_panel_rows(&key, li, inner_w, panel_window);
            if rows.is_empty() {
                continue;
            }
            let start = at + 1;
            let len = rows.len();
            all_rows.splice(start..start, rows);
            panel_ranges.push((key, start, len));
        }
        // The chat is bottom-anchored: a short conversation sits at the bottom of the
        // area. Pad under the wordmark instead, so it stays at the top with the first
        // message right under it; the pad shrinks as the conversation grows and is gone
        // once the chat scrolls. Pad rows reuse the wordmark flag (decoration: blank,
        // not selected, not clicked).
        if wordmark_flags.first().copied().unwrap_or(false) && self.scroll_back == 0 {
            let wm_rows = all_rows.iter().filter(|r| r.wordmark).count();
            let pad = chat_h.saturating_sub(all_rows.len());
            for i in 0..pad {
                let mut r = all_rows[wm_rows - 1].clone();
                r.cs = 0;
                r.ce = 0;
                r.text = String::new();
                all_rows.insert(wm_rows + i, r);
            }
        }
        let total = all_rows.len();
        if self.last_visual_total > 0 && total > self.last_visual_total && self.scroll_back > 0 {
            let added = total - self.last_visual_total;
            self.scroll_back += added;
            self.unread_rows += added;
        }
        if self.scroll_back == 0 {
            self.unread_rows = 0;
        }
        self.last_visual_total = total;
        let offset = total.saturating_sub(chat_h + self.scroll_back);
        self.chat_rows = all_rows;
        self.chat_scroll_offset = offset;
        // the visible part of each open panel: the wheel over it scrolls that task's log
        for (key, start, len) in panel_ranges {
            let vis_start = start.max(offset);
            let vis_end = (start + len).min(offset + chat_h as usize);
            if vis_start < vis_end {
                self.task_log_areas.push((
                    key,
                    Rect {
                        x: chat_a.x,
                        y: chat_a.y + (vis_start - offset) as u16,
                        width: chat_a.width,
                        height: (vis_end - vis_start) as u16,
                    },
                ));
            }
        }

        // the LAST thinking block, but only if it belongs to the running turn
        // (its rows sit after the newest user prompt): older blocks stay dim.
        let live_think_block: Option<usize> = {
            let last_user = user_flags.iter().rposition(|u| *u).unwrap_or(usize::MAX);
            let mut block: Option<usize> = None;
            let mut open = false;
            for (i, r) in self.chat_rows.iter().enumerate() {
                if r.think {
                    if !open {
                        open = true;
                        block = Some(i);
                    }
                } else {
                    open = false;
                }
            }
            block.filter(|&start| {
                self.chat_rows
                    .get(start)
                    .is_some_and(|r| r.line >= last_user)
            })
        };
        // render the visible window row by row with char-exact selection highlight
        let sel = self.selection_range(chat_a.y);
        // the wordmark kept in the chat: same gradient rows the splash draws
        let wordmark: Vec<Line> = if chat_lines.first().is_some_and(|l| l.wordmark) {
            self.wordmark_lines(inner_w).0
        } else {
            Vec::new()
        };
        let mut shown: Vec<Line> = Vec::new();
        if let Some(splash) = self.splash_lines(chat_a.width as usize, chat_h) {
            shown = splash;
        } else {
            // Clickable markdown links: label ranges per view line, re-found in the
            // displayed text so timestamp/asciify rewrites never shift them. The live
            // stream pseudo-line (index chat_lines.len()) gets the same treatment.
            let mut link_ranges: Vec<Vec<(usize, usize, usize)>> = chat_lines
                .iter()
                .map(|l| link_label_ranges(&l.text, &l.links))
                .collect();
            if !self.stream.is_empty() {
                let (t, refs) = take_links(&self.stream.replace("**", "").replace('`', ""));
                link_ranges.push(link_label_ranges(&t, &refs));
            }
            for g in offset..total.min(offset + chat_h as usize) {
                let Some(row) = self.chat_rows.get(g) else {
                    continue;
                };
                // an inline sub-agent log row draws in its own tone; decoration of its task line
                if let Some(tone) = row.panel {
                    shown.push(Line::from(Span::styled(
                        row.text.clone(),
                        self.theme.style(tone),
                    )));
                    continue;
                }
                // the ?todos fold line is a button: clicking it opens /todo, hover lights it
                let is_fold = row.text.contains("项已入待办") || row.text.contains("more in /todo");
                if is_fold {
                    self.todos_fold_area = Rect {
                        x: chat_a.x,
                        y: chat_a.y + (g - offset) as u16,
                        width: inner_w as u16,
                        height: 1,
                    };
                }
                // a wordmark row draws its gradient line (the nth of the 5 rows of the
                // wordmark line); it is decoration: not selected, not clicked
                if row.wordmark {
                    // pad rows (blank text) fill the space under the wordmark
                    if row.text.is_empty() {
                        shown.push(Line::from(""));
                        continue;
                    }
                    let n = chat_lines.get(row.line).map_or(0, |l| {
                        l.text.chars().take(row.cs).filter(|&c| c == '\n').count()
                    });
                    if let Some(line) = wordmark.get(n) {
                        shown.push(line.clone());
                    } else {
                        shown.push(Line::from(row.text.clone()));
                    }
                    continue;
                }
                let tone = tones.get(row.line).copied().unwrap_or(Tone::Text);
                let style = if is_fold && self.todos_fold_hover {
                    self.theme.style(Tone::Selected)
                } else {
                    self.theme.style(tone)
                };
                let chars: Vec<char> = row.text.chars().collect();
                let (s_from, s_to) = match sel {
                    Some((ra, ca, rb, cb)) if ra <= g && g <= rb => {
                        let from = if g == ra { ca.min(chars.len()) } else { 0 };
                        let to = if g == rb {
                            cb.min(chars.len())
                        } else {
                            chars.len()
                        };
                        (from, to.max(from))
                    }
                    _ => (0, 0),
                };
                // rounded bubble frame rows: ╭─╮ / ╰─╯ in the bubble's own style
                if row.border {
                    // same width as the text rows: x + interior + │ + space each side
                    let block = (inner_w as usize).saturating_sub(row.x as usize + BUBBLE_MARGIN);
                    // a top border is always followed by this frame's text row; a
                    // bottom one is not (the previous bubble's bottom border is also
                    // user-flagged, so looking backwards misclassifies adjacent bubbles)
                    let is_top = self
                        .chat_rows
                        .get(g + 1)
                        .is_some_and(|n| n.user && !n.border);
                    let edge = if is_top {
                        ("╭", "╮")
                    } else {
                        ("╰", "╯")
                    };
                    let frame = format!(
                        "{}{}{}",
                        edge.0,
                        "─".repeat(block.saturating_sub(2)),
                        edge.1
                    );
                    shown.push(Line::from(vec![
                        Span::raw(" ".repeat(row.x as usize)),
                        Span::styled(
                            frame,
                            if self.bubble_fill {
                                self.theme.user_bubble(style, true)
                            } else {
                                self.theme.style(Tone::Muted)
                            },
                        ),
                    ]));
                    continue;
                }
                let mut pad = if row.user {
                    vec![Span::raw(" ".repeat(row.x as usize))]
                } else {
                    Vec::new()
                };
                if row.think {
                    // "▍ " gutter (left quarter block: fills the cell's full height, so
                    // consecutive rows join without the per-row seam a box glyph like ┃
                    // shows); the color scrolls down the live block while a turn runs
                    let local = live_think_block.map_or(g, |b| g.saturating_sub(b));
                    let live =
                        self.busy && self.animations && live_think_block.is_some_and(|b| g >= b);
                    let color = thinking_bar_color(self.think_frame, local, live);
                    pad.push(Span::styled("▍".to_string(), Style::default().fg(color)));
                    pad.push(Span::raw(" "));
                }
                let base = if row.user {
                    self.theme.user_bubble(style, self.bubble_fill)
                } else {
                    style
                };
                if sel.is_some() && s_to > s_from {
                    let mut spans = pad;
                    spans.push(Span::styled(
                        chars[..s_from].iter().collect::<String>(),
                        base,
                    ));
                    spans.push(Span::styled(
                        chars[s_from..s_to].iter().collect::<String>(),
                        base.reversed(),
                    ));
                    spans.push(Span::styled(chars[s_to..].iter().collect::<String>(), base));
                    shown.push(Line::from(spans));
                } else if row.user && !self.user_bubble {
                    // Claude Code mode: same theme, left-aligned, full-width bg
                    let ranges = link_ranges.get(row.line).map(Vec::as_slice).unwrap_or(&[]);
                    let src: Vec<char> = texts
                        .get(row.line)
                        .map(|t| t.chars().collect())
                        .unwrap_or_default();
                    let fill = (inner_w as usize).saturating_sub(display_width(&row.text) + 2);
                    let mut spans = vec![Span::styled(" ".to_string(), base)];
                    spans.extend(link_row_spans(
                        &chars,
                        &src,
                        row.cs,
                        ranges,
                        base,
                        self.theme.link(),
                    ));
                    spans.push(Span::styled(format!("{}", " ".repeat(fill + 1)), base));
                    shown.push(Line::from(spans));
                } else if row.user {
                    // │ text │ — the interior padded so the right bar closes the block.
                    // The frame is x + max_row_width + 4 wide (layout_user_bubbles), so the
                    // interior holds exactly that width: -4, not -5, or a row that fills the
                    // bubble pushes its │ one column past the ╮ above it.
                    let maxw =
                        (inner_w as usize).saturating_sub(row.x as usize + 4 + BUBBLE_MARGIN);
                    // on a terminal too narrow for the frame, clip rather than push the │ past it
                    let text = clip_to_width(&row.text, maxw);
                    let fill = maxw.saturating_sub(display_width(&text));
                    let ranges = link_ranges.get(row.line).map(Vec::as_slice).unwrap_or(&[]);
                    let src: Vec<char> = texts
                        .get(row.line)
                        .map(|t| t.chars().collect())
                        .unwrap_or_default();
                    let clipped: Vec<char> = text.chars().collect();
                    let mut spans = pad;
                    spans.push(Span::styled("│ ".to_string(), base));
                    spans.extend(link_row_spans(
                        &clipped,
                        &src,
                        row.cs,
                        ranges,
                        base,
                        self.theme.link(),
                    ));
                    spans.push(Span::styled(format!("{} │", " ".repeat(fill)), base));
                    shown.push(Line::from(spans));
                } else if row.think {
                    let mut spans = pad;
                    // the 🤖 (or ASCII *) heading a block stays upright; only the reasoning is italic
                    let icon = [THINK_ICON, THINK_ICON_ASCII]
                        .into_iter()
                        .find(|i| row.text.starts_with(i));
                    match icon {
                        Some(icon) => {
                            spans.push(Span::styled(
                                icon.to_string(),
                                style.remove_modifier(Modifier::ITALIC),
                            ));
                            spans.push(Span::styled(row.text[icon.len()..].to_string(), style));
                        }
                        None => spans.push(Span::styled(row.text.clone(), style)),
                    }
                    shown.push(Line::from(spans));
                } else if gear_running.get(row.line).copied().unwrap_or(false)
                    && row.text.starts_with("⚙")
                {
                    // the tool is still running: the gear itself cycles color
                    let rest = row.text.strip_prefix("⚙ ").unwrap_or(&row.text).to_string();
                    let mut spans = pad;
                    spans.push(Span::styled(
                        "⚙ ".to_string(),
                        Style::default().fg(gear_color(
                            if self.animations { self.think_frame } else { 0 },
                            true,
                        )),
                    ));
                    spans.push(Span::styled(rest, style));
                    shown.push(Line::from(spans));
                } else {
                    // clickable link labels draw as filled accent chips; the rest
                    // keeps the line's tone. Ranges are char indices into the source
                    // view line; map them into this wrap row, skipping the '\n' the
                    // wrapper drops.
                    let ranges = link_ranges.get(row.line).map(Vec::as_slice).unwrap_or(&[]);
                    let src: Vec<char> = texts
                        .get(row.line)
                        .map(|t| t.chars().collect())
                        .unwrap_or_default();
                    let spans = link_row_spans(
                        &chars,
                        &src,
                        row.cs,
                        ranges,
                        style,
                        self.theme.link(),
                    );
                    shown.push(Line::from(spans));
                }
            }
        }
        f.render_widget(Paragraph::new(Text::from(shown)), chat_a);
        self.prompt_header = None;
        // The header names the prompt the view has scrolled past. It shows while
        // scrolled back (as before) — and, following the bottom, when the turn's own
        // answer has grown past the prompt that started it: the prompt is out of
        // sight and the header is what brings it back (one click, no scroll hunt).
        let header_shown = if self.scroll_back > 0 {
            self.prompt_above(offset, &tones, chat_h)
        } else {
            self.newest_prompt_out_of_sight(chat_h).map(|(line, back)| {
                let text = Self::prompt_header_text(&self.chat_lines()[line].text)
                    .unwrap_or_default();
                (text, back)
            })
        };
        if chat_a.height > 1
            && let Some((text, back)) = header_shown
        {
            let area = Rect {
                height: 1,
                ..chat_a
            };
            let label = clip_to_width(
                &tr!("{text}  · 点击跳到这条提示" | "{text}  · click to jump to this prompt"),
                area.width as usize,
            );
            f.render_widget(
                Paragraph::new(label).style(self.theme.style(Tone::Muted).reversed()),
                area,
            );
            self.prompt_header = Some((area, back));
        }
        // toast: top-right of the chat, one row below the prompt header (which owns row 0
        // while scrolled back), so neither covers the other
        let toast_row = u16::from(self.prompt_header.is_some());
        let success = self.theme.style(Tone::Success);
        if let Some(text) = self.live_toast()
            && chat_a.height > toast_row
            && chat_a.width > 4
        {
            // clip_to_width pads to the full width: trim so the toast hugs the right edge
            let label = clip_to_width(&format!(" ✓ {text}"), chat_a.width as usize - 3)
                .trim_end()
                .to_string()
                + " ";
            let w = display_width(&label) as u16;
            let area = Rect {
                x: chat_a.x + chat_a.width.saturating_sub(w + 1),
                y: chat_a.y + toast_row,
                width: w,
                height: 1,
            };
            f.render_widget(Paragraph::new(label).style(success.reversed()), area);
        }
        // the selection's "发送到输入框" label, right where the drag ended
        if let Some((_, rect)) = &self.sel_send {
            let label = format!("[ {} ]", t("发送到输入框", "Send to input"));
            f.render_widget(
                Paragraph::new(label).style(self.theme.style(Tone::Success).reversed()),
                *rect,
            );
        }
        // the paste preview: cursor on (or mouse over) a collapsed chip shows head+tail in a
        // box above the input (grok-style); Enter or double-click expands it in place
        self.paste_preview_area = Rect::default();
        if let Some(pi) = self.paste_preview()
            && let Some(p) = self.pastes.get(pi)
        {
            let raw: String = self.input[p.start..p.end].iter().collect();
            let all: Vec<&str> = raw.split('\n').collect();
            let mut body: Vec<Line> = Vec::new();
            let head = if all.len() > 6 { 3 } else { all.len() };
            for l in &all[..head] {
                body.push(Line::from((*l).to_string()));
            }
            if all.len() > 6 {
                body.push(Line::styled(
                    format!("… ({} more lines)", all.len() - 6),
                    self.theme.style(Tone::Muted),
                ));
                for l in &all[all.len() - 3..] {
                    body.push(Line::from((*l).to_string()));
                }
            }
            body.push(Line::styled(
                t(
                    "回车 / 双击 展开为可编辑原文",
                    "Enter / double-click to expand",
                ),
                self.theme.style(Tone::Muted),
            ));
            let h = (body.len() as u16 + 2).min(self.input_area.y);
            if h >= 4 && self.input_area.width > 0 {
                let area = Rect {
                    x: self.input_area.x,
                    y: self.input_area.y - h,
                    width: self.input_area.width.min(100),
                    height: h,
                };
                let block =
                    ratatui::widgets::Block::bordered().border_style(self.theme.style(Tone::Muted));
                let inner = block.inner(area);
                f.render_widget(block, area);
                let lines: Vec<Line> = body.into_iter().take(inner.height as usize).collect();
                f.render_widget(Paragraph::new(lines), inner);
                self.paste_preview_area = area;
            }
        }
        self.jump_area = Rect::default();
        if jump_h == 1 {
            // widest label that fits — on a narrow phone terminal the hint drops first
            let n = self.unread_rows;
            let news = if n > 0 {
                tr!("{n} 行新内容 · " | "{n} new lines · ")
            } else {
                String::new()
            };
            let labels = [
                tr!(" ↓ {news}ctrl+end 回到底部 " | " ↓ {news}ctrl+end back to the bottom "),
                tr!(" ↓ {news}点击回到底部 " | " ↓ {news}click to go back to the bottom "),
                tr!(" ↓ {news}回到底部 " | " ↓ {news}back to the bottom "),
                tr!(
                    " ↓ {}新 · 回到底部 " | " ↓ {} new · back to the bottom ",
                    if n > 0 { format!("{n}") } else { String::new() }
                ),
                t(" ↓ 回到底部 ", " ↓ back to the bottom ").to_string(),
                " ↓ ".to_string(),
            ];
            let label = labels
                .into_iter()
                .find(|l| display_width(l) <= jump_a.width as usize)
                .unwrap_or_else(|| " ↓ ".to_string());
            let width = (display_width(&label) as u16).min(jump_a.width);
            self.jump_area = Rect {
                x: jump_a.x + jump_a.width.saturating_sub(width) / 2,
                y: jump_a.y,
                width,
                height: 1,
            };
            f.render_widget(
                Paragraph::new(label).style(self.theme.style(Tone::Badge)),
                self.jump_area,
            );
        }

        // the queue's always-expanded block: drawn above the input by draw_queue_block,
        // which owns queue_buttons (per-item [改][并入][删], bulk actions, header click)

        // the Background Center: inside the input box, Running / Unread finished / History
        // sections; each row carries clickable actions (log · session · stop · read · worktree)
        if self.background_manage && manage_h > 0 {
            let inner = Rect {
                x: INPUT_X,
                y: manage_a.y + 1,
                width: area.width.saturating_sub(INPUT_X + 2).max(2),
                height: manage_h,
            };
            self.input_spines(
                f,
                Rect {
                    x: 0,
                    y: inner.y,
                    width: area.width,
                    height: manage_h,
                },
            );
            let rows = self.background_panel_rows();
            self.background_buttons.clear();
            self.background_rows.clear();
            if rows.is_empty() {
                f.render_widget(
                    Paragraph::new(t(
                        "没有后台任务 · /bg <描述> 启动一个",
                        "Nothing in the background · /bg <what to do> starts one",
                    ))
                    .style(self.theme.style(Tone::Muted)),
                    inner,
                );
            } else {
                let uids = self.background_visible_uids();
                let sel = self.background_sel.min(uids.len().saturating_sub(1));
                let keep = inner.height.max(1) as usize;
                self.background_page = keep;
                // the stored window offset is the wheel's: clamp it to the rows on hand,
                // never snap it back to the selection (which may be scrolled out of view)
                let start = self.background_scroll.min(rows.len().saturating_sub(keep));
                self.background_scroll = start;
                let btn_style = self.theme.style(Tone::Button);
                let stop_style = self.theme.style(Tone::Warning);
                let mut item_i = 0usize;
                for (ri, row) in rows.iter().enumerate() {
                    let is_item = matches!(row, BgPanelRow::Item(_));
                    if ri < start || ri >= start + keep {
                        if is_item {
                            item_i += 1;
                        }
                        continue;
                    }
                    let y = inner.y + (ri - start) as u16;
                    match row {
                        BgPanelRow::Section(label) => {
                            f.render_widget(
                                Paragraph::new(Span::styled(
                                    format!("── {label} ──"),
                                    self.theme.style(Tone::Muted),
                                )),
                                Rect {
                                    x: inner.x,
                                    y,
                                    width: inner.width,
                                    height: 1,
                                },
                            );
                        }
                        BgPanelRow::Item(uid) => {
                            let Some(it) = self.background_items.get(uid) else {
                                item_i += 1;
                                continue;
                            };
                            let selected = item_i == sel;
                            let actions = self.background_row_actions(it);
                            let buttons_w: u16 = actions
                                .iter()
                                .map(|(l, _)| display_width(l) as u16)
                                .sum::<u16>()
                                + actions.len().saturating_sub(1) as u16;
                            let text_w = inner
                                .width
                                .saturating_sub(buttons_w.saturating_add(2))
                                .max(4);
                            let marker = if selected { "❯ " } else { "  " };
                            let icon = Self::background_status_icon(it.status, self.ascii);
                            let kind = Self::background_kind_label(it.kind);
                            let unread = if it.unread { "• " } else { "" };
                            let mut line = format!("{marker}{icon} {kind} {unread}{}", it.title);
                            if it.status == BgStatus::Running
                                && let Some(stage) = self.background_progress_stage(it)
                            {
                                line.push_str(" · ");
                                line.push_str(stage);
                            }
                            let tone = if selected {
                                Tone::Badge
                            } else if it.status == BgStatus::Running {
                                Tone::Text
                            } else {
                                Tone::Muted
                            };
                            let text_rect = Rect {
                                x: inner.x,
                                y,
                                width: text_w,
                                height: 1,
                            };
                            f.render_widget(
                                Paragraph::new(clip_to_width(&line, text_w as usize))
                                    .style(self.theme.style(tone)),
                                text_rect,
                            );
                            self.background_rows.push((text_rect, item_i));
                            // buttons right-aligned, one column apart
                            let mut bx = inner.x + inner.width;
                            for (label, action) in actions.iter().rev() {
                                let w = display_width(label) as u16;
                                if w > bx.saturating_sub(inner.x) {
                                    break;
                                }
                                let rect = Rect {
                                    x: bx - w,
                                    y,
                                    width: w,
                                    height: 1,
                                };
                                let style = if matches!(action, BgAction::Stop(_)) {
                                    stop_style
                                } else {
                                    btn_style
                                };
                                f.render_widget(
                                    Paragraph::new(label.clone()).style(style),
                                    rect,
                                );
                                self.background_buttons.push((rect, action.clone()));
                                bx = rect.x.saturating_sub(1);
                            }
                            item_i += 1;
                        }
                    }
                }
            }
        } else {
            self.background_buttons.clear();
            self.background_rows.clear();
        }

        // the /problems manager: inside the input box, one row per diagnostic the language
        // servers reported for files tango edited; [填入] writes that file's fix request into
        // the draft (nothing is sent), the rule's keys copy or clear the list
        if self.problems_manage && manage_h > 0 {
            let inner = Rect {
                x: INPUT_X,
                y: manage_a.y + 1,
                width: area.width.saturating_sub(INPUT_X + 2).max(2),
                height: manage_h,
            };
            self.input_spines(
                f,
                Rect {
                    x: 0,
                    y: inner.y,
                    width: area.width,
                    height: manage_h,
                },
            );
            let rows = self.problem_rows();
            self.problems_rows.clear();
            self.problems_fill_buttons.clear();
            if rows.is_empty() {
                f.render_widget(
                    Paragraph::new(t(
                        "没有诊断 · tango 编辑文件后，语言服务器报告的问题列在这里",
                        "No diagnostics · the problems language servers report for files tango edited are listed here",
                    ))
                    .style(self.theme.style(Tone::Muted)),
                    inner,
                );
            } else {
                // the window follows the selection (no stored offset), as it did in the dialog
                let keep = (inner.height.saturating_sub(1) as usize).max(1);
                let sel = self.problems_sel.min(rows.len() - 1);
                let start = sel.saturating_sub(keep - 1);
                let fill = t("[填入]", "[Fill]");
                let fill_w = display_width(&fill) as u16 + 1;
                for (i, (text, severity)) in rows.iter().enumerate().skip(start).take(keep) {
                    let selected = i == sel;
                    let tone = if selected {
                        Tone::Badge
                    } else {
                        severity.tone()
                    };
                    let head = if selected { "❯ " } else { "  " };
                    let y = inner.y + (i - start) as u16;
                    let r = Rect {
                        x: inner.x,
                        y,
                        width: inner.width.saturating_sub(fill_w + 1),
                        height: 1,
                    };
                    f.render_widget(
                        Paragraph::new(format!(
                            "{head}{}",
                            clip_to_width(text, r.width.saturating_sub(2) as usize)
                        ))
                        .style(self.theme.style(tone)),
                        r,
                    );
                    self.problems_rows.push((r, i));
                    let b = Rect {
                        x: inner.x + inner.width.saturating_sub(fill_w),
                        y,
                        width: fill_w,
                        height: 1,
                    };
                    f.render_widget(Paragraph::new(fill).style(self.theme.style(Tone::Button)), b);
                    self.problems_fill_buttons.push((b, i));
                }
                // the bulk actions live on the rule's keys (`y 复制 · x 清空`), which are
                // themselves clickable — no second row of buttons in a box this short
            }
        } else {
            self.problems_rows.clear();
            self.problems_fill_buttons.clear();
        }

        // the /todo manager: inside the input box (its rule, its spines), every entry with
        // its two buttons, and the kept ideas below a section rule
        if self.todo_manage && manage_h > 0 {
            let inner = Rect {
                x: INPUT_X,
                y: manage_a.y + 1,
                width: area.width.saturating_sub(INPUT_X + 2).max(2),
                height: manage_h,
            };
            self.input_spines(
                f,
                Rect {
                    x: 0,
                    y: inner.y,
                    width: area.width,
                    height: manage_h,
                },
            );
            let n = self.todos.len();
            self.todo_buttons.clear();
            let btn_style = self.theme.style(Tone::Button);
            let del_style = self.theme.style(Tone::Warning);
            let iw = inner.width as usize;
            let mut y = inner.y;
            for (i, item) in self.todos.iter().enumerate() {
                if y >= inner.y + inner.height {
                    break;
                }
                let ascii = self.ascii;
                let (badge, head, b1_label, b2_label, act1, act2) = match &item.kind {
                    TodoKind::Choice { question, .. } => (
                        if ascii { "?" } else { "❓" },
                        question.clone(),
                        t("[展开]", "[Expand]"),
                        t("[忽略]", "[Dismiss]"),
                        TodoAction::Expand(i),
                        TodoAction::Drop(i),
                    ),
                    TodoKind::Suggest { text } => (
                        if ascii { "*" } else { "💡" },
                        text.clone(),
                        t("[执行]", "[Run]"),
                        t("[丢弃]", "[Drop]"),
                        TodoAction::Run(i),
                        TodoAction::Drop(i),
                    ),
                    TodoKind::Note { text, done } => (
                        if ascii {
                            if *done {
                                "x"
                            } else if self.working_todo.as_deref() == Some(text.as_str()) {
                                "~"
                            } else {
                                "o"
                            }
                        } else if *done {
                            "☑"
                        } else if self.working_todo.as_deref() == Some(text.as_str()) {
                            "⚙"
                        } else {
                            "☐"
                        },
                        text.clone(),
                        t("[去做]", "[Work]"),
                        if *done {
                            t("[取消]", "[Cancel]")
                        } else {
                            t("[完成]", "[Done]")
                        },
                        TodoAction::Work(i),
                        TodoAction::Done(i),
                    ),
                };
                let b2_style = if matches!(&item.kind, TodoKind::Note { .. }) {
                    btn_style
                } else {
                    del_style
                };
                let head_style = if matches!(&item.kind, TodoKind::Note { done: true, .. }) {
                    Style::default().add_modifier(Modifier::CROSSED_OUT | Modifier::DIM)
                } else {
                    Style::default()
                };
                let head: String = head.chars().take(iw.saturating_sub(22)).collect();
                let text_area = Rect {
                    x: inner.x,
                    y,
                    width: inner.width.saturating_sub(20),
                    height: 1,
                };
                let (marker, row_style) = if i == self.todo_sel.min(n.saturating_sub(1)) {
                    ("❯", self.theme.style(Tone::Badge))
                } else {
                    (" ", Style::default())
                };
                f.render_widget(
                    Paragraph::new(format!("{marker}{badge} {head}"))
                        .style(row_style.patch(head_style)),
                    text_area,
                );
                let b1 = Rect {
                    x: inner.x + inner.width.saturating_sub(14),
                    y,
                    width: 7,
                    height: 1,
                };
                let b2 = Rect {
                    x: inner.x + inner.width.saturating_sub(7),
                    y,
                    width: 7,
                    height: 1,
                };
                f.render_widget(Paragraph::new(b1_label).style(btn_style), b1);
                f.render_widget(Paragraph::new(b2_label).style(b2_style), b2);
                self.todo_buttons.push((b1, act1));
                self.todo_buttons.push((b2, act2));
                y += 1;
            }
            if n == 0 && self.someday_items.is_empty() {
                f.render_widget(
                    Paragraph::new(t("（空 · /todo <内容> 记一条；Tango 的 ?choice/?suggest/?todos 也收进这里）", "(empty · /todo <text> adds one; Tango's ?choice/?suggest/?todos land here too)")),
                    inner,
                );
            }
            // the kept ideas: same list, different file — move one up or drop it
            if !self.someday_items.is_empty() && y < inner.y + inner.height {
                f.render_widget(
                    Paragraph::new(Span::styled(
                        format!(" ── {} ──", t("备查", "kept for later")),
                        self.theme.style(Tone::Muted),
                    )),
                    Rect {
                        x: inner.x,
                        y,
                        width: inner.width,
                        height: 1,
                    },
                );
                y += 1;
                for (j, (_, _id, when, text)) in self.someday_items.iter().enumerate() {
                    if y >= inner.y + inner.height {
                        break;
                    }
                    let sel = n + 1 + j; // the section rule is not selectable; rows follow it
                    let head: String = text.chars().take(iw.saturating_sub(26)).collect();
                    let (marker, row_style) = if self.todo_sel == sel {
                        ("❯", self.theme.style(Tone::Badge))
                    } else {
                        (" ", self.theme.style(Tone::Muted))
                    };
                    f.render_widget(
                        Paragraph::new(format!("{marker}◇ [{when}] {head}")).style(row_style),
                        Rect {
                            x: inner.x,
                            y,
                            width: inner.width.saturating_sub(20),
                            height: 1,
                        },
                    );
                    let b1 = Rect {
                        x: inner.x + inner.width.saturating_sub(16),
                        y,
                        width: 9,
                        height: 1,
                    };
                    let b2 = Rect {
                        x: inner.x + inner.width.saturating_sub(7),
                        y,
                        width: 7,
                        height: 1,
                    };
                    f.render_widget(
                        Paragraph::new(t("[转待办]", "[To to-do]")).style(btn_style),
                        b1,
                    );
                    f.render_widget(Paragraph::new(t("[删除]", "[Delete]")).style(del_style), b2);
                    self.todo_buttons.push((b1, TodoAction::SomedayUp(j)));
                    self.todo_buttons.push((b2, TodoAction::SomedayDrop(j)));
                    y += 1;
                }
            }
        } else {
            self.todo_buttons.clear();
        }

        // 「这条消息」: the one surface that still floats. It is a context menu — it names a
        // place in the chat, not the prompt — so it hangs under the bubble that was clicked
        // and covers nothing else: no scrim, no dimming, the conversation stays readable
        if self.prompt_menu.is_some() {
            let w = dialog_width(area.width)
                .min(46)
                .min(area.width.saturating_sub(2));
            let h = 7 + HINT_ROWS;
            let (cx, cy) = self.prompt_menu_at;
            // one column left of the click, and below it; flipped up when the box would run
            // past the input, clamped so it never leaves the screen
            let x = cx
                .saturating_sub(1)
                .min(area.width.saturating_sub(w + 1))
                .min(area.width.saturating_sub(1));
            let below = cy + 1;
            let y = if below + h <= self.input_area.y.saturating_sub(1) {
                below
            } else {
                cy.saturating_sub(h).max(1)
            };
            let pop = Rect {
                x,
                y,
                width: w,
                height: h,
            };
            self.prompt_menu_area = pop;
            let inner = dialog_frame(
                &mut self.hint_buttons,
                f,
                pop,
                t("这条消息", "This message"),
                t(
                    "↑↓/悬停 选择 · enter/数字/点击 执行 · esc 关闭",
                    "↑↓/hover select · enter/number/click run · esc close",
                ),
                self.theme,
            );
            self.prompt_menu_buttons.clear();
            let mut y = inner.y;
            for (i, (n, label)) in [
                (
                    1u8,
                    t(
                        "复制原文（还原换行）",
                        "Copy the original (line breaks restored)",
                    ),
                ),
                (
                    2u8,
                    t(
                        "编辑重发（回滚到这句之前）",
                        "Edit and resend (rewind to before it)",
                    ),
                ),
                (3u8, t("原样重发", "Resend as it was")),
                (4u8, t("引用到输入框", "Quote into the input box")),
                (
                    5u8,
                    t(
                        "截断此前上下文（保留聊天）",
                        "Cut context before here (keep chat)",
                    ),
                ),
                (
                    6u8,
                    t(
                        "回滚到这里（代码+对话）",
                        "Rewind to here (code + conversation)",
                    ),
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let row = Rect {
                    x: inner.x,
                    y,
                    width: inner.width,
                    height: 1,
                };
                // the lit row: ▸ pointer + highlight, like the quick-reply picker
                let lit = i == self.prompt_menu_sel;
                let style = if lit {
                    self.theme.style(Tone::Selected)
                } else {
                    self.theme.style(Tone::Text)
                };
                let mark = if lit { "▸" } else { " " };
                f.render_widget(
                    Paragraph::new(format!("{mark} {n}. {label}")).style(style),
                    row,
                );
                self.prompt_menu_buttons.push((row, n));
                y += 1;
            }
        }

        // the choices panel: a reserved layout row between chat and input (the
        // chat scrolls up to make room — never covered), question wrapped whole
        if let Some(c) = self.choices.clone()
            && !self.choices_collapsed
            && panel_h > 0
        {
            self.choice_rows.clear();
            // No frame of its own: the rows sit inside the input box, right under its rule
            // (the rule carries the title and the keys — drawn with the input, below),
            // between the box's own side spines and on its tint. The box grew to hold them.
            let inner = Rect {
                x: INPUT_X,
                y: panel_a.y + 1,
                width: area.width.saturating_sub(INPUT_X + 2).max(2),
                height: panel_h,
            };
            self.input_spines(
                f,
                Rect {
                    x: 0,
                    y: inner.y,
                    width: area.width,
                    height: panel_h,
                },
            );
            // the question wraps at the dialog width — long asks stay fully readable; a
            // stand-in ask (nothing before ?choice) is the title already: no second copy
            let q_style = self.theme.style(Tone::Selected);
            let mut y = inner.y;
            if !Self::is_stand_in_ask(&c.question, self.chat_language()) {
                let q_rows = wrap_chat_rows(&[c.question.clone()], inner.width.max(1) as usize);
                for (qi, qr) in q_rows.iter().enumerate().take(inner.height as usize) {
                    f.render_widget(
                        Paragraph::new(qr.text.clone()).style(q_style),
                        Rect {
                            x: inner.x,
                            y: inner.y + qi as u16,
                            width: inner.width,
                            height: 1,
                        },
                    );
                }
                y += q_rows.len() as u16;
            }
            // bar-indented preview block: what the ask is about (commands, paths) —
            // wrapped at the dialog width, nothing cut
            let bar = self.theme.style(Tone::Muted);
            let text_w = inner.width.saturating_sub(4).max(1) as usize;
            for line in &c.preview {
                for lr in wrap_chat_rows(&[line.clone()], text_w) {
                    if y >= inner.bottom() {
                        break; // clipped on a short terminal: never past the frame
                    }
                    f.render_widget(
                        Paragraph::new(format!("│ {}", lr.text)).style(bar),
                        Rect {
                            x: inner.x + 2,
                            y,
                            width: inner.width.saturating_sub(2),
                            height: 1,
                        },
                    );
                    y += 1;
                }
            }
            // keep the selected row reachable when the panel is taller than the space:
            // scroll by option index, never silently leave the highlighted row off-screen.
            // The explain row below the options is selectable too (index `options.len()`):
            // it lies below them, so it is on screen only when the options above it fit
            // (the budget already reserves its row and the own-answer line under it).
            // The scroll is derived from the selection every frame — starting from the
            // top — so a taller terminal (or picking the explain row) brings the options
            // back instead of keeping an old, deeper window.
            let show_explain = !c.predicted && !c.quick;
            let reserve = 1 + u16::from(show_explain);
            let budget = inner.bottom().saturating_sub(y).saturating_sub(reserve);
            let opt_height = |opt: &ChoiceOption| {
                let head_w = (5 + usize::from(c.options.len() >= 10)) as u16;
                let mut h = wrap_chat_rows(
                    &[opt.label.clone()],
                    inner.width.saturating_sub(head_w).max(1) as usize,
                )
                .len() as u16;
                if let Some(note) = &opt.note {
                    h += wrap_chat_rows(
                        &[note.clone()],
                        inner.width.saturating_sub(6).max(1) as usize,
                    )
                    .len() as u16;
                }
                h
            };
            let n_opt = c.options.len();
            let mut scroll = 0usize;
            if budget > 0 && !c.options.is_empty() {
                loop {
                    let mut used = 0u16;
                    let mut visible = 0usize;
                    for opt in c.options.iter().skip(scroll) {
                        let h = opt_height(opt);
                        if used + h > budget && visible > 0 {
                            break;
                        }
                        used = used.saturating_add(h);
                        visible += 1;
                        if used >= budget {
                            break;
                        }
                    }
                    // rows on screen counting the explain row: it appears after the options
                    // only when all of them (from `scroll` on) fit
                    let all_options = scroll + visible >= n_opt;
                    let rows_shown = scroll + visible + usize::from(all_options && show_explain);
                    if visible == 0 || c.sel < rows_shown {
                        break;
                    }
                    scroll += 1;
                }
            }
            for (i, opt) in c.options.iter().enumerate().skip(scroll) {
                let style = if i == c.sel {
                    self.theme.style(Tone::Badge)
                } else {
                    self.theme.style(Tone::Text)
                };
                let marker = if i == c.sel { "❯" } else { " " };
                let head = format!("{}. {marker} ", i + 1);
                let head_w = display_width(&head) as u16;
                // the label wraps under its number, every row clickable: nothing is cut
                let label_rows = wrap_chat_rows(
                    &[opt.label.clone()],
                    inner.width.saturating_sub(head_w).max(1) as usize,
                );
                for (li, lr) in label_rows.iter().enumerate() {
                    if y >= inner.bottom() {
                        break; // clipped on a short terminal: never past the frame
                    }
                    let row = Rect {
                        x: inner.x,
                        y,
                        width: inner.width,
                        height: 1,
                    };
                    let text = if li == 0 {
                        format!("{head}{}", lr.text)
                    } else {
                        format!("{}{}", " ".repeat(head_w as usize), lr.text)
                    };
                    f.render_widget(Paragraph::new(text).style(style), row);
                    self.choice_rows.push((row, i));
                    y += 1;
                }
                // muted annotation rows — clicking one picks the option above too;
                // wrapped at the dialog width, nothing cut
                if let Some(note) = &opt.note {
                    for nr in wrap_chat_rows(
                        &[note.clone()],
                        inner.width.saturating_sub(6).max(1) as usize,
                    ) {
                        if y >= inner.bottom() {
                            break;
                        }
                        let note_row = Rect {
                            x: inner.x + 4,
                            y,
                            width: inner.width.saturating_sub(4),
                            height: 1,
                        };
                        f.render_widget(
                            Paragraph::new(nr.text.clone()).style(self.theme.style(Tone::Muted)),
                            note_row,
                        );
                        self.choice_rows.push((note_row, i));
                        y += 1;
                    }
                }
            }
            // the built-in explain row: ask the model to walk through every
            // option, then re-present the block (a predictions panel has none)
            if !c.predicted && !c.quick && y < inner.bottom() {
                let erow = Rect {
                    x: inner.x,
                    y,
                    width: inner.width,
                    height: 1,
                };
                let n = c.options.len();
                let emarker = if c.sel == n { "❯" } else { " " };
                let estyle = if c.sel == n {
                    self.theme.style(Tone::Badge)
                } else {
                    self.theme.style(Tone::Muted)
                };
                f.render_widget(
                    Paragraph::new(tr!(
                        "{}. {emarker} {} 详细解释各选项"
                            | "{}. {emarker} {} Explain these options",
                        n + 1,
                        if self.ascii { "?" } else { "❓" }
                    ))
                    .style(estyle),
                    erow,
                );
                self.choice_rows.push((erow, n));
            }
            // the own-answer line, last inside the frame: where the typing goes while the
            // panel is open (the input box below shows no draft then) — Enter sends it.
            // On a terminal too short for the whole panel the last rows are left out
            // (Esc hides it; the list is still in /todo): never drawn past the frame.
            // (under an explain row the answer sits one row lower, as it always did)
            let ay = y + u16::from(c.suggest.is_none() && !c.predicted && !c.quick);
            if ay < inner.bottom() {
                let arow = Rect {
                    x: inner.x,
                    y: ay,
                    width: inner.width,
                    height: 1,
                };
                self.draw_own_answer(f, arow);
            }
        }

        // the standing to-do panel: the open notes and the kept ideas, read-only — the
        // dialog (`/todo`) is where a row is acted on
        self.todo_panel_area = todo_a;
        if todo_h > 0 {
            let title = t(
                "待办 · 备查 · /todo hide 关闭",
                "To-dos · Kept · /todo hide",
            );
            let inner = crate::dialog::render_dialog_plain(f, todo_a, &title, self.theme);
            let mut y = inner.y;
            for (i, item) in self.todos.iter().enumerate() {
                if y >= inner.y + inner.height {
                    break;
                }
                let ascii = self.ascii;
                let (badge, text) = match &item.kind {
                    TodoKind::Choice { question, .. } => {
                        (if ascii { "?" } else { "❓" }, question.clone())
                    }
                    TodoKind::Suggest { text } => (if ascii { "*" } else { "💡" }, text.clone()),
                    TodoKind::Note { text, done } => (
                        if ascii {
                            if *done { "x" } else { "o" }
                        } else if *done {
                            "☑"
                        } else {
                            "☐"
                        },
                        text.clone(),
                    ),
                };
                let head: String = text
                    .chars()
                    .take(inner.width.saturating_sub(4) as usize)
                    .collect();
                let style = if i == self.todo_sel {
                    self.theme.style(Tone::Selected)
                } else {
                    self.theme.style(Tone::Text)
                };
                f.render_widget(
                    Paragraph::new(format!("{badge} {}. {head}", i + 1)).style(style),
                    Rect {
                        x: inner.x,
                        y,
                        width: inner.width,
                        height: 1,
                    },
                );
                y += 1;
            }
            for (_, _, when, text) in self.someday_items.iter().take(3) {
                if y >= inner.y + inner.height {
                    break;
                }
                let head: String = text
                    .chars()
                    .take(inner.width.saturating_sub(14) as usize)
                    .collect();
                let badge = if self.ascii { "◇" } else { "◇" };
                f.render_widget(
                    Paragraph::new(format!("{badge} [{when}] {head}"))
                        .style(self.theme.style(Tone::Muted)),
                    Rect {
                        x: inner.x,
                        y,
                        width: inner.width,
                        height: 1,
                    },
                );
                y += 1;
            }
            if y < inner.y + inner.height {
                f.render_widget(
                    Paragraph::new(t(
                        "（没有待办 · /todo <内容> 记一条）",
                        "(nothing on the list · /todo <text> adds one)",
                    ))
                    .style(self.theme.style(Tone::Muted)),
                    Rect {
                        x: inner.x,
                        y,
                        width: inner.width,
                        height: 1,
                    },
                );
            }
        }

        // the pinned running-backgrounds strip above the input: every Running row from the
        // Background Center, with its latest live stage, even while a turn runs. A click on
        // the strip opens the full Center (/tasks).
        self.background_running_area = if bg_run_h > 0 { bg_run_a } else { Rect::default() };
        if bg_run_h > 0 {
            let items = self.background_running_items();
            let spin = self.background_running_spinner();
            let title = tr!(
                "{} 后台运行中 ({}) · 点这里或 /tasks 管理"
                    | "{} Background running ({}) · click here or /tasks",
                spin,
                items.len()
            );
            let inner = crate::dialog::render_dialog_plain(f, bg_run_a, &title, self.theme);
            for (i, it) in items.iter().take(inner.height as usize).enumerate() {
                let spin = self.background_running_spinner();
                let kind = Self::background_kind_label(it.kind);
                let mut text = format!("{spin} {kind} {}", it.title);
                let elapsed = self.background_elapsed_text(it);
                if !elapsed.is_empty() {
                    text.push_str(" · ");
                    text.push_str(&elapsed);
                }
                if let Some(stage) = self.background_progress_stage(it) {
                    text.push_str(" · ");
                    text.push_str(stage);
                }
                let text = clip_to_width(&text, inner.width as usize);
                f.render_widget(
                    Paragraph::new(text).style(self.theme.style(Tone::Text)),
                    Rect {
                        x: inner.x,
                        y: inner.y + i as u16,
                        width: inner.width,
                        height: 1,
                    },
                );
            }
        }

        // the always-expanded queue block above the input: header, rows, bulk actions and a
        // separator line between the queue and the input rule
        self.draw_queue_block(f, queue_a, area.width, manage_h);

        // the choices panel: a reserved layout row between chat and input (the
        if let Some(p) = &self.popup {
            let ph = (p.items.len().min(6) + 2) as u16 + HINT_ROWS;
            let pop = Rect {
                x: 0,
                y: if panel_h > 0 {
                    panel_a.y
                } else if todo_h > 0 {
                    todo_a.y
                } else if note_h > 0 {
                    note_a.y
                } else if queue_h > 0 {
                    queue_a.y
                } else {
                    input_a.y
                }
                .saturating_sub(ph),
                width: area.width,
                height: ph,
            };
            let title = match p.kind {
                PopKind::Slash => t("命令补全", "Command completion"),
                PopKind::File => t("文件引用", "File reference"),
                PopKind::Arg => t("参数补全", "Argument completion"),
                PopKind::History => t("输入历史 · 新的在下", "Input history · newest last"),
            };
            self.popup_area = pop;
            let hint = match p.kind {
                PopKind::Arg => t(
                    "tab 下一个 · shift+tab 上一个 · enter 执行 · esc 关闭",
                    "tab next · shift+tab previous · enter run · esc close",
                ),
                PopKind::History => t(
                    "↑↓ 选择 · enter 跳到该处 · esc 关闭",
                    "↑↓ select · enter jump there · esc close",
                ),
                PopKind::Slash => t(
                    "tab 补全 · enter 执行 · esc 关闭",
                    "tab complete · enter run · esc close",
                ),
                PopKind::File => t("tab/enter 选择 · esc 关闭", "tab/enter select · esc close"),
            };
            let inner = dialog_frame(&mut self.hint_buttons, f, pop, title, hint, self.theme);
            // keep the selection in view: 6 rows show, a long list (models) scrolls
            let skip = p.sel.saturating_sub(5);
            let rows: Vec<Line> = p
                .items
                .iter()
                .enumerate()
                .skip(skip)
                .map(|(i, item)| {
                    let style = if i == p.sel {
                        self.theme.style(Tone::Badge)
                    } else {
                        self.theme.style(Tone::Muted)
                    };
                    let desc = p.descs.get(i).cloned().unwrap_or_default();
                    Line::from(Span::styled(format!(" {item:<24}{desc}"), style))
                })
                .collect();
            f.render_widget(Paragraph::new(rows), inner);
        }

        // input rule: work state on the left, and on long turns a rotating tip on the right
        // (Claude Code-style "⌞ Tip:" without spending a layout row)
        let tip = if self.busy
            && let Some(t0) = self.turn_started
            && t0.elapsed().as_secs() >= 30
        {
            Some(Self::tip_for(t0.elapsed().as_secs()))
        } else {
            None
        };
        let anim = if self.busy && self.animations {
            let since = self
                .last_output
                .map_or(std::time::Duration::ZERO, |t| t.elapsed());
            let tool_running = self.tool_in_flight();
            let band = band_state(since, tool_running);
            let speed = band.speed();
            let frames = self.think_frame.saturating_sub(self.sweep_frame).min(8) as u64;
            self.sweep_pos = self.sweep_pos.wrapping_add(frames * speed);
            self.sweep_frame = self.think_frame;
            Some((self.sweep_pos, band))
        } else {
            None
        };
        // the rule's right end: a rotating tip on long turns, and while idle the git labels —
        // `─ idle ─────── commit · push ─` — one click each (commit preloads /commit, push runs)
        let dash = self.theme.style(Tone::Muted);
        // the choices panel is open: this rule is the top of a box that holds the panel's
        // rows as well, and its left end names the panel where the work ("空闲") otherwise
        // sits; the panel's keys take the right end
        let panel_open = self
            .choices
            .as_ref()
            .is_some_and(|_| !self.choices_collapsed)
            && panel_h > 0
            && secret_h == 0
            && perm_h == 0
            && pick_h == 0
            && manage_h == 0;
        let secret_open = secret_h > 0;
        let perm_open = perm_h > 0;
        let ack_open = ack_h > 0 && self.full_access.is_some();
        let manage_open = manage_h > 0
            && (self.todo_manage
                || self.queue_manage
                || self.problems_manage
                || self.background_manage);
        let pick_open = pick_h > 0 && self.picker.is_some();
        let rule_y = if secret_open {
            secret_a.y
        } else if perm_open {
            perm_a.y
        } else if ack_open {
            ack_a.y
        } else if manage_open {
            manage_a.y
        } else if pick_open {
            pick_a.y
        } else if panel_open {
            panel_a.y
        } else {
            input_a.y
        };
        let bg_badge = self.background_badge_text();
        let bg_visible = self.background_badge_visible();
        let rule_right: Vec<Span<'static>> =
            if secret_open || perm_open || ack_open || manage_open || pick_open || panel_open {
                Vec::new()
            } else if let Some(tp) = tip {
                let mut items: Vec<Span<'static>> = Vec::new();
                if let Some(b) = bg_badge.clone() {
                    items.push(Span::styled(b, self.theme.style(Tone::Button)));
                    items.push(Span::styled(" · ", dash));
                    items.push(Span::styled(format!("{tp} ─"), dash));
                } else {
                    items.push(Span::styled(format!(" {tp} ─"), dash));
                }
                items
            } else if !self.busy {
                // idle: the git labels (when there is work in them) and always 下一步
                let label = self.theme.style(Tone::Success);
                let mut items: Vec<Span<'static>> = Vec::new();
                // the BG span sits before the actions/next labels in both busy and idle rules
                if let Some(b) = bg_badge.clone() {
                    items.push(Span::styled(b, self.theme.style(Tone::Button)));
                }
                let sep = |items: &mut Vec<Span<'static>>| {
                    if !items.is_empty() {
                        items.push(Span::styled(" · ", dash));
                    }
                };
                // the commit label retires once a commit turn found nothing of this work: the
                // remaining dirt is other sessions' WIP, and the button would only answer
                // "nothing to commit" again — until the tree changes
                let commit_retired =
                    self.commit_judged_sig.is_some() && self.commit_judged_sig == self.git_sig;
                // one actions button collapses commit/push/…; next stays its own label
                if (self.git_dirty && !commit_retired) || self.git_ahead {
                    sep(&mut items);
                    items.push(Span::styled(t("动作 ▾", "actions ▾"), label));
                }
                sep(&mut items);
                items.push(Span::styled(t("下一步", "next"), label));
                items.push(Span::styled(" ─", dash));
                items
            } else if let Some(b) = bg_badge.clone() {
                // busy before the tip rotates: the BG span alone
                vec![
                    Span::styled(b, self.theme.style(Tone::Button)),
                    Span::styled(" ─", dash),
                ]
            } else {
                Vec::new()
            };
        let panel_title = self.choice_title();
        let perm_keys = t(
            "y 允许 · n 拒绝 · esc 取消",
            "y allow · n deny · esc cancel",
        )
        .to_string();
        let secret_keys = t("enter 保存 · esc 取消", "enter save · esc cancel").to_string();
        let mut rule_row = Self::rule_line(
            &if secret_open {
                self.secret_view(area.width)
                    .map(|v| v.0)
                    .unwrap_or_default()
            } else if perm_open {
                self.perm_view(area.width, area.height)
                    .map(|v| v.0)
                    .unwrap_or_default()
            } else if ack_open {
                self.ack_title()
            } else if manage_open {
                self.manage_title()
            } else if pick_open {
                self.picker_title().to_string()
            } else if panel_open {
                panel_title.clone()
            } else {
                self.timed_work_text()
            },
            rule_right,
            area.width as usize,
            self.theme.style(Tone::Muted),
            self.theme.style(if self.busy {
                Tone::Success
            } else if self.exit_pending() {
                Tone::Warning
            } else {
                Tone::Muted
            }),
            anim,
        );
        Self::round_corners(&mut rule_row, self.theme.style(Tone::Muted));
        // the git labels' rects: walk the spans the rule is made of
        let mut rule_x = 0u16;
        for sp in rule_row.spans.iter() {
            let w = display_width(sp.content.as_ref()) as u16;
            if sp.content == "动作 ▾" || sp.content == "actions ▾" {
                self.rule_label_areas.push((
                    RuleLabel::Actions,
                    Rect {
                        x: rule_x,
                        y: rule_y,
                        width: w,
                        height: 1,
                    },
                ));
            } else if sp.content == "下一步" || sp.content == "next" {
                self.rule_label_areas.push((
                    RuleLabel::Next,
                    Rect {
                        x: rule_x,
                        y: rule_y,
                        width: w,
                        height: 1,
                    },
                ));
            } else if bg_visible && bg_badge.as_deref() == Some(sp.content.as_ref()) {
                self.rule_label_areas.push((
                    RuleLabel::Background,
                    Rect {
                        x: rule_x,
                        y: rule_y,
                        width: w,
                        height: 1,
                    },
                ));
            }
            rule_x = rule_x.saturating_add(w);
        }
        f.render_widget(
            Paragraph::new(rule_row),
            Rect {
                x: 0,
                y: rule_y,
                width: area.width,
                height: 1,
            },
        );
        // after the rule itself: drawn any earlier, the rule's dashes would cover it
        if secret_open {
            let w = (display_width(&secret_keys) as u16 + 1).min(area.width.saturating_sub(4));
            if w >= 8 {
                let at = Rect {
                    x: area.width - 1 - w,
                    y: rule_y,
                    width: w,
                    height: 1,
                };
                let found = crate::dialog::draw_hint_row(f, &secret_keys, at, self.theme);
                self.hint_buttons.extend(found);
            }
        }
        if perm_open {
            // y / n / esc at the rule's right end, clickable like every other key hint
            let w = (display_width(&perm_keys) as u16 + 1).min(area.width.saturating_sub(4));
            if w >= 8 {
                let at = Rect {
                    x: area.width - 1 - w,
                    y: rule_y,
                    width: w,
                    height: 1,
                };
                let found = crate::dialog::draw_hint_row(f, &perm_keys, at, self.theme);
                self.hint_buttons.extend(found);
            }
        }
        if ack_open {
            let keys = self.ack_keys();
            let w = (crate::dialog::hint_one_row_width(&keys) as u16 + 1)
                .min(area.width.saturating_sub(4));
            if w >= 8 {
                let at = Rect {
                    x: area.width - 1 - w,
                    y: rule_y,
                    width: w,
                    height: 1,
                };
                let found = crate::dialog::draw_hint_row(f, &keys, at, self.theme);
                self.hint_buttons.extend(found);
            }
        }
        if manage_open {
            let keys = self.manage_keys();
            let w = (crate::dialog::hint_one_row_width(&keys) as u16 + 1)
                .min(area.width.saturating_sub(4));
            let w = (crate::dialog::hint_first_row_width(&keys, w) + 1) as u16;
            if w >= 8 {
                let at = Rect {
                    x: area.width - 1 - w,
                    y: rule_y,
                    width: w,
                    height: 1,
                };
                let found = crate::dialog::draw_hint_row(f, &keys, at, self.theme);
                self.hint_buttons.extend(found);
            }
        }
        if pick_open {
            let keys = self.picker_rule_keys();
            let w = (crate::dialog::hint_one_row_width(&keys) as u16 + 1)
                .min(area.width.saturating_sub(4));
            let w = (crate::dialog::hint_first_row_width(&keys, w) + 1) as u16;
            if w >= 8 {
                let at = Rect {
                    x: area.width - 1 - w,
                    y: rule_y,
                    width: w,
                    height: 1,
                };
                let found = crate::dialog::draw_hint_row(f, &keys, at, self.theme);
                self.hint_buttons.extend(found);
            }
        }
        if panel_open {
            // the keys, over the rule's dashes at its right end; the hint's first row only
            // (a narrow box shows its leading segments), never over the title or the corner
            let hint = self.choice_hint();
            let after_title = display_width(&panel_title) as u16 + 3; // "─ " and a space
            let room = area.width.saturating_sub(after_title + 2);
            // + 1: the hint always keeps one column to itself at the right
            let w = (crate::dialog::hint_one_row_width(&hint) as u16 + 1).min(room);
            // only the first row (a narrow box shows the hint's leading segments), and it
            // ends one column before the corner whatever it wrapped at
            let w = (crate::dialog::hint_first_row_width(&hint, w) + 1) as u16;
            if w >= 8 {
                let at = Rect {
                    x: area.width - 1 - w,
                    y: rule_y,
                    width: w,
                    height: 1,
                };
                let found = crate::dialog::draw_hint_row(f, &hint, at, self.theme);
                self.hint_buttons.extend(found);
            }
        }
        // the box under the rule: text rows between two accent spines, the tint only inside
        // them, and a real bottom border — the frame cells stay on the terminal's own
        // background, the tint fills the interior alone
        let block = Rect {
            x: 0,
            y: input_a.y + 1,
            width: area.width,
            height: input_a.height.saturating_sub(1),
        };
        let text_rows = block.height.saturating_sub(1); // the last block row is the border
        if block.height > 0 && block.width > 0 {
            let tint = self.theme.input_bg();
            let frame = self.theme.style(Tone::Muted);
            // interior only: from inside the left border to before the right one, text rows only
            f.render_widget(
                Paragraph::new("").style(Style::default().bg(tint)),
                Rect {
                    x: 1,
                    width: block.width.saturating_sub(2),
                    height: text_rows,
                    ..block
                },
            );
            // the side borders: plain frame, on the terminal's own background
            if text_rows > 0 {
                let borders: Vec<Line> = (0..text_rows)
                    .map(|_| Line::from(Span::styled("│", frame)))
                    .collect();
                f.render_widget(
                    Paragraph::new(borders.clone()),
                    Rect {
                        width: 1,
                        height: text_rows,
                        ..block
                    },
                );
                if block.width >= 2 {
                    f.render_widget(
                        Paragraph::new(borders),
                        Rect {
                            x: block.width - 1,
                            width: 1,
                            height: text_rows,
                            ..block
                        },
                    );
                }
            }
            // the bottom border: a real line, corners and dashes in the muted frame colour
            let w = block.width as usize;
            let border = format!("╰{}╯", "─".repeat(w.saturating_sub(2)));
            f.render_widget(
                Paragraph::new(Span::styled(border, self.theme.style(Tone::Muted))),
                Rect {
                    y: block.y + text_rows,
                    height: 1,
                    ..block
                },
            );
        }
        let text_w = Self::input_text_w(area.width);
        let layout = self.input_layout(text_w);
        let visible = self.input_visible();
        let input_scroll = layout.cursor_row.saturating_sub(visible - 1);
        let input_lines: Vec<Line> = match self.input_sel {
            Some((a, b)) if a != b => {
                let (a, b) = (a.min(b), a.max(b));
                let hl = Style::default().reversed();
                layout
                    .lines
                    .iter()
                    .zip(&layout.starts)
                    .map(|(line, &start)| {
                        let chars: Vec<char> = line.chars().collect();
                        let from = a.saturating_sub(start).min(chars.len());
                        let to = b.saturating_sub(start).min(chars.len());
                        if start == usize::MAX || from >= to {
                            return Line::from(line.clone());
                        }
                        Line::from(vec![
                            Span::raw(chars[..from].iter().collect::<String>()),
                            Span::styled(chars[from..to].iter().collect::<String>(), hl),
                            Span::raw(chars[to..].iter().collect::<String>()),
                        ])
                    })
                    .collect()
            }
            _ => layout.lines.into_iter().map(Line::from).collect(),
        };
        let text_top = self.input_text_top();
        // the choices panel carries the typing on its own-answer line: no draft here then;
        // a masked secret prompt hides the draft too
        let hide_draft = self.own_answer_focused() || self.secret.is_some();
        if !hide_draft {
            f.render_widget(
                Paragraph::new(input_lines).scroll((input_scroll as u16, 0)),
                Rect {
                    x: INPUT_X,
                    y: text_top,
                    width: text_w,
                    height: visible as u16,
                },
            );
        }
        if !hide_draft {
            f.set_cursor_position(Position::new(
                INPUT_X + layout.cursor_col as u16,
                text_top + (layout.cursor_row - input_scroll) as u16,
            ));
        }

        // model/session/command picker overlay
        if let Some(p) = &self.picker {
            let filtered = p.filtered_items();
            // display rows: a group header precedes the first item of each group
            // (model picker groups by source platform; headers are never selectable)
            enum PickRow<'a> {
                Header(&'a str),
                Item(usize),
            }
            let mut display: Vec<PickRow> = Vec::with_capacity(filtered.len());
            let mut last_group: Option<&str> = None;
            for (i, it) in filtered.iter().enumerate() {
                if !it.group.is_empty() && last_group != Some(it.group.as_str()) {
                    display.push(PickRow::Header(it.group.as_str()));
                    last_group = Some(it.group.as_str());
                }
                display.push(PickRow::Item(i));
            }
            let two_line = Picker::session_scoped(p.kind)
                || p.kind == PickerKind::Worktree
                || p.kind == PickerKind::Hygiene
                || p.kind == PickerKind::Storage;
            let per = if two_line { 2usize } else { 1 };
            let line_count = display
                .iter()
                .map(|r| match r {
                    PickRow::Item(_) => per,
                    _ => 1,
                })
                .sum::<usize>();
            let pagination = usize::from(line_count > 14);
            let query_rows = usize::from(p.filterable());
            let (win_rows, _, pag_rows, hint_rows, _) = self
                .picker_metrics(area.width, area.height)
                .unwrap_or((14, query_rows, pagination, 0, 14));
            let pagination = pag_rows;
            let shown = win_rows;
            let h = (line_count.min(shown * per) + pagination + query_rows + 2) as u16
                + HINT_ROWS;
            let w = dialog_width(area.width);
            let pop = if p.kind == PickerKind::Mode || p.kind == PickerKind::Model {
                // a dropdown anchored to the label that opens it (the input info row),
                // growing upward: left edge at the label, bottom edge just above it,
                // clamped so it never runs off the right edge or the top
                let anchor = if p.kind == PickerKind::Mode {
                    self.mode_area
                } else {
                    self.model_area
                };
                if anchor.y > 0 {
                    Rect {
                        x: anchor.x.min(area.width.saturating_sub(w)),
                        y: anchor.y.saturating_sub(h),
                        width: w,
                        height: h,
                    }
                } else {
                    Rect {
                        x: (area.width.saturating_sub(w)) / 2,
                        y: (area.height.saturating_sub(h)) / 2,
                        width: w,
                        height: h,
                    }
                }
            } else {
                Rect {
                    x: (area.width.saturating_sub(w)) / 2,
                    y: (area.height.saturating_sub(h)) / 2,
                    width: w,
                    height: h,
                }
            };
            let title = self.picker_title();
            let hint = self.picker_hint();
            // inline (the usual case): the picker is the top of the input box — its rule
            // carries the title and the keys, its rows sit between the box's side spines.
            // Framed only while a permission request holds the box.
            let inner = if perm_h == 0 {
                let at = Rect {
                    x: INPUT_X,
                    y: pick_a.y + 1,
                    width: area.width.saturating_sub(INPUT_X + 2).max(2),
                    height: pick_h,
                };
                self.input_spines(
                    f,
                    Rect {
                        x: 0,
                        y: at.y,
                        width: area.width,
                        height: pick_h,
                    },
                );
                at
            } else {
                self.modal_rect = Some(pop);
                dialog_frame(&mut self.hint_buttons, f, pop, title, hint, self.theme)
            };
            let label_w = (inner.width as usize).saturating_sub(28);
            let sel_row = display
                .iter()
                .position(|r| matches!(r, PickRow::Item(i) if *i == p.sel))
                .unwrap_or(0);
            let keep = shown.saturating_sub(1);
            let start = if sel_row < keep {
                0
            } else {
                sel_row - (keep - 1)
            };
            self.picker_area = if perm_h == 0 {
                Rect {
                    x: 0,
                    y: pick_a.y,
                    width: area.width,
                    height: pick_h,
                }
            } else {
                pop
            };
            let win = &display[start..(start + shown).min(display.len())];
            self.picker_rows = win
                .iter()
                .flat_map(|r| match r {
                    // one entry per terminal row: a two-line item is clickable on both its
                    // rows, a header on none (the mouse maps terminal rows, not display rows)
                    PickRow::Item(i) => vec![Some(*i); per],
                    PickRow::Header(_) => vec![None],
                })
                .collect();
            let mut rows: Vec<Line> = win
                .iter()
                .flat_map(|slot| -> Vec<Line> {
                    match slot {
                        PickRow::Header(g) => vec![Line::from(Span::styled(
                            format!(" ── {} ──", g),
                            self.theme.style(Tone::Muted),
                        ))],
                        PickRow::Item(i) => {
                            let it = filtered[*i];
                            // pickers with number hotkeys (no query line) show the digit that
                            // picks the row, beside the current mark and the pointer; the warn
                            // slot is always blank here (only the filterable model picker warns)
                            let marks = if p.filterable() {
                                format!(
                                    "{}{} {}",
                                    if it.warn { "⚠" } else { " " },
                                    if it.current { "✓" } else { " " },
                                    if *i == p.sel { "▸" } else { " " }
                                )
                            } else {
                                format!(
                                    "{:>2}{} {}",
                                    i + 1,
                                    if it.current { "✓" } else { " " },
                                    if *i == p.sel { "▸" } else { " " }
                                )
                            };
                            // a dirty worktree is not a "warn row": its state column says so
                            let row_warn = it.warn && p.kind != PickerKind::Worktree;
                            let style = if row_warn {
                                self.theme.style(Tone::Muted)
                            } else if *i == p.sel {
                                self.theme.style(Tone::Selected)
                            } else {
                                self.theme.style(Tone::Text)
                            };
                            if p.kind == PickerKind::Worktree {
                                // columns, not a sentence: name (padded to the widest), branch,
                                // state, age; the path on a muted row beneath
                                let f: Vec<&str> = it.label.split('\u{1}').collect();
                                let name = f.first().copied().unwrap_or("");
                                let (branch, state, age) = (
                                    f.get(1).copied().unwrap_or(""),
                                    f.get(2).copied().unwrap_or(""),
                                    f.get(3).copied().unwrap_or(""),
                                );
                                let name_w = filtered
                                    .iter()
                                    .filter_map(|o| o.label.split('\u{1}').next())
                                    .map(display_width)
                                    .max()
                                    .unwrap_or(0)
                                    .max(display_width(name));
                                let pad = " ".repeat(name_w.saturating_sub(display_width(name)));
                                let muted = self.theme.style(Tone::Muted);
                                let state_style = if it.warn {
                                    self.theme.style(Tone::Warning)
                                } else {
                                    muted
                                };
                                vec![
                                    Line::from(vec![
                                        Span::styled(format!(" {marks} "), style),
                                        Span::styled(format!("{name}{pad}"), style),
                                        Span::styled(format!("  {branch}"), muted),
                                        Span::styled(format!("  {state}"), state_style),
                                        Span::styled(format!("  {age}"), muted),
                                    ]),
                                    Line::from(Span::styled(
                                        format!(
                                            "      {}{}",
                                            it.note,
                                            if it.current {
                                                t("  · 你在这里", "  · you are here")
                                            } else {
                                                ""
                                            }
                                        ),
                                        muted,
                                    )),
                                ]
                            } else if two_line {
                                // Claude Code style: title row + muted meta row beneath
                                let note: String = it
                                    .note
                                    .chars()
                                    .take((inner.width as usize).saturating_sub(8))
                                    .collect();
                                vec![
                                    Line::from(Span::styled(
                                        format!(" {marks} {}", it.label),
                                        style,
                                    )),
                                    Line::from(Span::styled(
                                        format!("      {note}"),
                                        self.theme.style(Tone::Muted),
                                    )),
                                ]
                            } else {
                                let pad = label_w.saturating_sub(display_width(&it.label));
                                // the model picker names the reasoning level beside the context window
                                let note = match p.effort_shown(&it.id) {
                                    Some(level) if it.note.is_empty() => format!("effort {level}"),
                                    Some(level) => format!("{} · effort {level}", it.note),
                                    None => it.note.clone(),
                                };
                                // clip the note by DISPLAY width to the room actually left after
                                // the label (char-count truncation cut CJK/English notes short)
                                let prefix = format!(" {marks} {}{} ", it.label, " ".repeat(pad));
                                let avail =
                                    (inner.width as usize).saturating_sub(display_width(&prefix));
                                let note = clip_to_width(&note, avail);
                                vec![Line::from(Span::styled(format!("{prefix}{note}"), style))]
                            }
                        }
                    }
                })
                .collect();
            if p.filterable() {
                let label = if p.tagging.is_some() {
                    t("标签 (空格/逗号分隔)", "Tags (space/comma separated)")
                } else if p.renaming.is_some() {
                    t("重命名", "Rename")
                } else if p.kind == PickerKind::Cwd {
                    t("目录", "Directory")
                } else {
                    t("搜索", "Search")
                };
                let mut search = format!(" {label}: {}", p.query);
                if p.kind == PickerKind::Session {
                    // the manager's chips ride on the search line: scope · idle · state · sort ·
                    // total. The scope chips spell out what the list is filtered to — the exact
                    // directory (ctrl+a lifts it) and, with ctrl+b, the exact branch — so nobody
                    // has to guess whether "this project" means here or everywhere.
                    if p.all_projects || p.cwd_filter().is_empty() {
                        search.push_str(&format!(" · {}", t("所有项目", "all projects")));
                    } else {
                        // deep paths would push the rest of the chips off the line: keep the
                        // tail (the part that names the project) and mark the cut
                        let mut dir = tilde_home(&p.cwd_filter());
                        if display_width(&dir) > 48 {
                            while display_width(&dir) > 47 {
                                let mut it = dir.chars();
                                it.next();
                                dir = it.as_str().to_string();
                            }
                            dir = format!("…{dir}");
                        }
                        search.push_str(&format!(" · {}{}", t("目录 ", "dir "), dir));
                    }
                    if p.branch_only {
                        let branch = p.branch_filter();
                        let branch = if branch.is_empty() {
                            t("无（不是 git 仓库）", "none (not a git repo)").to_string()
                        } else {
                            clip_to_width(&branch, 48)
                        };
                        search.push_str(&format!(" · {}{branch}", t("分支 ", "branch ")));
                    }
                    if let Some(d) = p.session_idle {
                        search.push_str(&format!(" · {}{d}d", t("闲置>", "idle>")));
                    }
                    if !p.session_state.is_empty() {
                        let st = match p.session_state.as_str() {
                            "live" => t("运行中", "live"),
                            "archived" => t("已归档", "archived"),
                            "trash" => t("回收站", "trash"),
                            other => other,
                        };
                        search.push_str(&format!(" · {}{st}", t("状态=", "state=")));
                    }
                    if !p.session_sort.is_empty() && p.session_sort != "activity" {
                        let so = match p.session_sort.as_str() {
                            "created" => t("创建时间", "created"),
                            "messages" => t("消息数", "messages"),
                            "cost" => t("花费", "cost"),
                            other => other,
                        };
                        search.push_str(&format!(" · {}{so}", t("排序=", "sort=")));
                    }
                    if p.session_total > 0 {
                        search.push_str(&format!(
                            " · {}{}/{}",
                            t("已加载 ", "loaded "),
                            p.items.len(),
                            p.session_total
                        ));
                    }
                }
                rows.insert(
                    0,
                    Line::from(Span::styled(search, self.theme.style(Tone::Muted))),
                );
            }
            if perm_h == 0 {
                // the rule shows the short keys; the full list (m/d/n for worktrees, ←→ for
                // the model picker …) stays as rows under the items, still clickable
                let at = Rect {
                    x: inner.x,
                    y: inner.y + inner.height.saturating_sub(hint_rows as u16),
                    width: inner.width,
                    height: hint_rows as u16,
                };
                let found = crate::dialog::draw_hint_row(f, hint, at, self.theme);
                self.hint_buttons.extend(found);
            }
            if pagination > 0 && line_count > shown * per {
                let nums: Vec<usize> = win
                    .iter()
                    .filter_map(|r| match r {
                        PickRow::Item(i) => Some(*i),
                        PickRow::Header(_) => None,
                    })
                    .collect();
                let first = nums.first().copied().unwrap_or(0);
                let last = nums.last().copied().unwrap_or(first);
                rows.push(Line::from(Span::styled(
                    format!("   {}–{} / {}", first + 1, last + 1, filtered.len()),
                    self.theme.style(Tone::Muted),
                )));
            }
            // inline: the hint owns the bottom rows — keep the items out of them even when
            // the half-screen cap clips the list (framed dialogs already exclude the hint)
            let body_h = if perm_h == 0 {
                inner.height.saturating_sub(hint_rows as u16)
            } else {
                inner.height
            };
            f.render_widget(
                Paragraph::new(rows),
                Rect {
                    height: body_h,
                    ..inner
                },
            );
        }

        // the full-access (auto) acknowledgement dialog
        if let Some(ack) = self.full_access {
            // inside the input box, like every other prompt that needs an answer from you
            let inner = if ack_h > 0 {
                let at = Rect {
                    x: INPUT_X,
                    y: ack_a.y + 1,
                    width: area.width.saturating_sub(INPUT_X + 2).max(2),
                    height: ack_h,
                };
                self.input_spines(
                    f,
                    Rect {
                        x: 0,
                        y: at.y,
                        width: area.width,
                        height: ack_h,
                    },
                );
                at
            } else {
                let w = dialog_width(area.width);
                let h = (12 + HINT_ROWS).min(area.height);
                let popup = Rect {
                    x: (area.width.saturating_sub(w)) / 2,
                    y: (area.height.saturating_sub(h)) / 2,
                    width: w,
                    height: h,
                };
                self.modal_rect = Some(popup);
                let (at, ak) = (self.ack_title(), self.ack_keys());
                dialog_frame(&mut self.hint_buttons, f, popup, &at, &ak, self.theme)
            };
            let mut body = vec![
                Line::from(Span::styled(
                    t(
                        "启用后，任务可以直接执行以下操作，无需逐次请求你确认：",
                        "Once it is on, tasks can do the following without asking you each time:",
                    ),
                    self.theme.style(Tone::Muted),
                )),
                Line::from(""),
            ];
            for line in [
                t(
                    "• 写入、编辑任何路径下的文件（包括项目外）",
                    "• Write and edit files at any path (outside the project too)",
                ),
                t(
                    "• 执行任意 shell 命令（包括 rm、git push、安装依赖）",
                    "• Run any shell command (rm, git push, installing dependencies included)",
                ),
                t(
                    "• 访问网络、调用外部服务",
                    "• Reach the network and call external services",
                ),
            ] {
                body.push(Line::from(Span::styled(
                    line.to_string(),
                    self.theme.style(Tone::Text),
                )));
            }
            body.push(Line::from(""));
            body.push(Line::from(Span::styled(
                t("出错时可能无法撤销。建议只在可信的仓库或隔离环境里使用。", "When something goes wrong it may not be undoable. Use it only in a repository you trust or in an isolated environment."),
                self.theme.style(Tone::Warning),
            )));
            body.pop(); // the last blank row: the checkbox takes it
            let ascii = self.ascii;
            let box_char = if ascii {
                if ack { "[x]" } else { "[ ]" }
            } else if ack {
                "☑"
            } else {
                "☐"
            };
            let check_style = if ack {
                self.theme.style(Tone::Error)
            } else {
                self.theme.style(Tone::Muted)
            };
            let check_text = tr!("{box_char} 我已了解风险，并对自己的数据安全负责"
                | "{box_char} I understand the risks and am responsible for my own data");
            f.render_widget(Paragraph::new(body), inner);
            // last inner row: the checkbox (a button) on the left, 启用 on the right
            let row_y = inner.y + inner.height.saturating_sub(1);
            self.full_access_buttons.clear();
            let check_w = inner.width.saturating_sub(12).max(1);
            let check_rect = Rect {
                x: inner.x,
                y: row_y,
                width: check_w,
                height: 1,
            };
            let marker_style = self.theme.style(Tone::Badge);
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("❯ ", marker_style),
                    Span::styled(
                        check_text
                            .chars()
                            .take(check_w as usize - 2)
                            .collect::<String>(),
                        check_style,
                    ),
                ])),
                check_rect,
            );
            self.full_access_buttons
                .push((check_rect, FullAccessAction::Toggle));
            let enable_rect = Rect {
                x: inner.x + inner.width.saturating_sub(9),
                y: row_y,
                width: 8,
                height: 1,
            };
            f.render_widget(
                Paragraph::new(if ack {
                    t("[ 启用 ]", "[ Enable ]")
                } else {
                    t("[ 启用 ]", "[ Enable ]")
                })
                .style(if ack {
                    self.theme.style(Tone::Error)
                } else {
                    Style::default().add_modifier(Modifier::DIM)
                }),
                enable_rect,
            );
            self.full_access_buttons
                .push((enable_rect, FullAccessAction::Enable));
        } else {
            self.full_access_buttons.clear();
        }

        if let Some(viewer) = self.viewer.as_mut() {
            let w = dialog_width(area.width);
            let h = (area.height.saturating_sub(4)).max(8).min(area.height);
            let pop = Rect {
                x: (area.width.saturating_sub(w)) / 2,
                y: (area.height.saturating_sub(h)) / 2,
                width: w,
                height: h,
            };
            let title = viewer.title.clone();
            let hint = if viewer.transcript {
                t(
                    "/ 搜索 · n/N 匹配 · {/} prompt · y 复制 · esc 关闭",
                    "/ search · n/N next/previous match · {/} prompt · y copy · esc close",
                )
            } else {
                t(
                    "y 复制 · esc 关闭 · ↑↓/滚轮滚动 · ctrl+e 用 nvim 打开",
                    "y copy · esc close · ↑↓/wheel scroll · ctrl+e open in nvim",
                )
            };
            self.modal_rect = Some(pop);
            let inner = dialog_frame(&mut self.hint_buttons, f, pop, &title, hint, self.theme);
            let inner_width = inner.width.max(1) as usize;
            let search_rows =
                usize::from(viewer.transcript && (viewer.search_input || !viewer.query.is_empty()));
            let inner_height = inner.height.saturating_sub(search_rows as u16) as usize;
            let mut offset = 0;
            viewer.line_offsets = viewer
                .text
                .lines()
                .map(|line| {
                    let current = offset;
                    offset += display_width(line).div_ceil(inner_width).max(1);
                    current
                })
                .collect();
            viewer.max_scroll = offset.saturating_sub(inner_height);
            viewer.scroll = viewer.scroll.min(viewer.max_scroll);
            let body = Paragraph::new(viewer.text.clone())
                .wrap(Wrap { trim: false })
                .scroll((viewer.scroll.min(u16::MAX as usize) as u16, 0));
            f.render_widget(
                body,
                Rect {
                    height: inner_height as u16,
                    ..inner
                },
            );
            if search_rows > 0 {
                let status = if viewer.query.is_empty() {
                    String::new()
                } else if viewer.matches.is_empty() {
                    t(" · 无匹配", " · no match").into()
                } else {
                    format!(" · {}/{}", viewer.match_index + 1, viewer.matches.len())
                };
                let search_area = Rect {
                    y: inner.y + inner_height as u16,
                    height: 1,
                    ..inner
                };
                f.render_widget(
                    Paragraph::new(format!("/{}{status}", viewer.query))
                        .style(self.theme.style(Tone::Selected)),
                    search_area,
                );
                if viewer.search_input {
                    f.set_cursor_position(Position::new(
                        search_area.x + 1 + display_width(&viewer.query) as u16,
                        search_area.y,
                    ));
                }
            }
        }
        // a modal dialog stands on a scrim: the rest of the screen is dimmed, so its surface is
        // set apart whatever the terminal's own background is
        if let Some(keep) = self.modal_rect {
            crate::dialog::dim_outside(f, keep, self.theme);
        }
    }
}
