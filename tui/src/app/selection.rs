use super::*;

impl App {
    /// Terminal row → global row index (the renderer's own row list).
    pub(super) fn global_row(&self, term_row: u16, chat_y: u16) -> Option<usize> {
        let g = term_row.saturating_sub(chat_y) as usize + self.chat_scroll_offset;
        (g < self.chat_rows.len()).then_some(g)
    }

    /// Normalized selection as (row_a, col_a, row_b, col_b) in GLOBAL rows, a ≤ b.
    pub(super) fn selection_range(&self, chat_y: u16) -> Option<(usize, usize, usize, usize)> {
        let (a, b) = (self.sel_anchor_pos?, self.sel_end_pos?);
        let ga = self.global_row(a.0, chat_y)?;
        let gb = self.global_row(b.0, chat_y)?;
        let (ra, ca, rb, cb) = if (ga, a.1) <= (gb, b.1) {
            (ga, a.1, gb, b.1)
        } else {
            (gb, b.1, ga, a.1)
        };
        // screen columns → char indices (bubble rows carry an indent; CJK chars
        // are 2 columns wide — walking widths keeps both exact)
        let ca = self
            .chat_rows
            .get(ra)
            .map(|r| row_char_at(r, ca))
            .unwrap_or(0);
        let cb = self
            .chat_rows
            .get(rb)
            .map(|r| row_char_at(r, cb))
            .unwrap_or(0);
        Some((ra, ca, rb, cb))
    }

    /// The exact selected text: partial rows at both ends, full rows between.
    pub(super) fn selected_text(&self, chat_y: u16) -> Option<String> {
        let (ra, ca, rb, cb) = self.selection_range(chat_y)?;
        let mut out = String::new();
        let mut emitted = false;
        for g in ra..=rb.min(self.chat_rows.len().saturating_sub(1)) {
            let row = self.chat_rows.get(g)?;
            if row.border || row.wordmark {
                continue; // frame rows and the wordmark are decoration, never copied
            }
            let chars: Vec<char> = row.text.chars().collect();
            let from = if g == ra { ca.min(chars.len()) } else { 0 };
            let to = if g == rb {
                cb.min(chars.len())
            } else {
                chars.len()
            };
            if emitted {
                out.push('\n');
            }
            emitted = true;
            out.push_str(&chars[from..to].iter().collect::<String>());
        }
        (out.trim().len() > 0).then_some(out)
    }

    /// A clipboard copy that never touches the real clipboard under `cargo test`.
    pub(super) fn copy_to_clipboard(&self, text: &str) -> std::io::Result<()> {
        if cfg!(test) {
            return Ok(());
        }
        crate::clipboard::copy(text)
    }

    /// Left press in the chat area always starts a character-exact selection.
    /// Click targets (image chips, file paths, line-output viewers) are only
    /// acted on at release, so a drag begun anywhere can select text.
    pub(super) fn chat_press(&mut self, row: u16, column: u16) {
        self.sel_anchor_pos = Some((row, column));
        self.sel_end_pos = Some((row, column));
    }

    /// Map a chat-area position to (source line index, full line text, char index of
    /// the click within that line). Rebuilding the line from the wrap rows is what
    /// keeps the index in sync with what is on screen.
    pub(super) fn chat_line_hit(&self, row: u16, column: u16, chat_y: u16) -> Option<(usize, String, usize)> {
        let g = self.global_row(row, chat_y)?;
        // the wordmark and inline log rows are decoration: a click on them does nothing
        let hit_row = self.chat_rows.get(g)?;
        if hit_row.wordmark || hit_row.panel.is_some() {
            return None;
        }
        let li = hit_row.line;
        let mut full = String::new();
        let mut click_idx = 0usize;
        for (i, r) in self.chat_rows.iter().enumerate() {
            if r.line != li || r.panel.is_some() {
                continue;
            }
            if i < g {
                click_idx += r.text.chars().count();
            } else if i == g {
                click_idx += row_char_at(r, column);
            }
            full.push_str(&r.text);
        }
        Some((li, full, click_idx))
    }

    /// A double-click (press + release + press + release, no drag) in the chat
    /// area: an image chip under the cursor opens the image; a file path under
    /// the cursor opens the read-only viewer; a line with collapsed output opens
    /// the transcript viewer. Single clicks are handled in chat_release and
    /// never reach this.
    pub(super) fn chat_click(&mut self, row: u16, column: u16, chat_y: u16) {
        if let Some((li, full, click_idx)) = self.chat_line_hit(row, column, chat_y) {
            // a fold row toggles its fold: the header its turn, the summary its run
            if let Some(l) = self.chat_lines().get(li) {
                match l.fold {
                    Some(FoldRow::Turn) => {
                        let u = l.source_index;
                        if !self.folded_turns.insert(u) {
                            self.folded_turns.remove(&u);
                        }
                        return;
                    }
                    Some(FoldRow::Run) => {
                        self.toggle_run(l.source_index);
                        return;
                    }
                    None => {}
                }
            }
            if let Some(path) = self.image_chip_at(&full, click_idx) {
                self.open_image(&path);
                return;
            }
            if let Some(target) = self.link_at(li, &full, click_idx) {
                self.open_link(&target);
                return;
            }
            if let Some(path) = find_existing_file_path(&full, click_idx) {
                self.open_file_viewer(&path);
                return;
            }
            // a plain user bubble opens the prompt menu; collapsed pastes (lines
            // with output) keep their expand-to-viewer click below
            let source = self.chat_lines().get(li).map(|l| l.source_index);
            // clicking a thinking block expands / collapses it in place
            if let Some(line) = source
                .and_then(|i| self.lines.get_mut(i))
                .filter(|l| l.tone == Tone::Thinking)
            {
                line.expanded = !line.expanded;
                return;
            }
            if source
                .and_then(|i| self.lines.get(i))
                .is_some_and(|l| l.tone == Tone::User && l.output.is_none())
            {
                self.prompt_menu = source;
                self.prompt_menu_sel = 0;
                self.prompt_menu_at = (column, row);
                return;
            }
            // only a line that actually carries collapsed output opens the transcript
            // viewer — and only the line the hit above resolved to. (An earlier version
            // re-walked the rows with a naive wrap that ignored bubble borders, drifted
            // several lines below the click, and opened whatever output-bearing line
            // happened to sit there; plain prose and notices must do nothing.)
            if let Some(l) = self
                .chat_lines()
                .get(li)
                .filter(|l| l.output.is_some() || l.call.is_some())
            {
                self.open_line_viewer_quiet(l.source_index);
            }
        }
    }

    /// The original prompt behind a user bubble: strip the ❯ prefix, restore
    /// real newlines from the ⏎ flattening push_user applied.
    pub(super) fn prompt_original(&self) -> Option<String> {
        let idx = self.prompt_menu?;
        let line = self.lines.get(idx)?;
        if let Some(original) = &line.original_prompt {
            return Some(original.clone());
        }
        let text = &line.text;
        let body = text.strip_prefix("❯ ").unwrap_or(text);
        Some(body.replace(" ⏎ ", "\n"))
    }

    /// 1 复制原文
    pub(super) fn prompt_menu_copy(&mut self, serve: &mut Serve) {
        let _ = serve;
        if let Some(original) = self.prompt_original() {
            let head: String = original
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(40)
                .collect();
            match self.copy_to_clipboard(&original) {
                Ok(()) => self.toast(tr!("已复制原文：{head}" | "Copied the original: {head}")),
                Err(e) => self.push(tr!("复制失败：{e}" | "Copy failed: {e}"), Tone::Error),
            }
        }
        self.prompt_menu = None;
    }

    /// 2 编辑重发: locate the turn on the timeline, then editlast to it
    pub(super) fn prompt_menu_edit(&mut self, serve: &mut Serve) {
        if let Some(original) = self.prompt_original() {
            let head: String = original
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(40)
                .collect();
            self.edit_target_head = Some(head);
            self.prompt_timeline_action = PromptTimelineAction::Edit;
            let id = serve.command("timeline", vec![]);
            self.pending.push((id, Pending::TimelineMenu));
            self.push(t("⟲ 定位该回合中 …", "⟲ Locating that turn …"), Tone::Muted);
        }
        self.prompt_menu = None;
    }

    /// 3 原样重发
    pub(super) fn prompt_menu_resend(&mut self, serve: &mut Serve) {
        if let Some(original) = self.prompt_original() {
            self.push(
                t(
                    "↻ 原样重发（忙碌时自动排队）",
                    "↻ Resent as it was (queued while busy)",
                ),
                Tone::Muted,
            );
            self.submit_text(serve, original, vec![]);
        }
        self.prompt_menu = None;
    }

    /// 4 引用到输入框
    pub(super) fn prompt_menu_quote(&mut self) {
        if let Some(original) = self.prompt_original() {
            let head: String = original
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(40)
                .collect();
            self.input = tr!("关于「{head}」：" | "About {head}: ").chars().collect();
            self.cursor = self.input.len();
        }
        self.prompt_menu = None;
    }

    /// 5 回滚到这里：timeline first (to locate this message's turn), then rewind to
    /// before it — code, conversation and context together. Unlike 编辑重发 this keeps
    /// the prompt: it is a clean rewind, not an edit-and-resend.
    pub(super) fn prompt_menu_rewind(&mut self, serve: &mut Serve) {
        if self.prompt_original().is_some() {
            let head: String = self
                .prompt_original()
                .unwrap_or_default()
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(40)
                .collect();
            self.edit_target_head = Some(head);
            self.prompt_timeline_action = PromptTimelineAction::Rewind;
            let id = serve.command("timeline", vec![]);
            self.pending.push((id, Pending::TimelineMenu));
            self.push(t("⟲ 定位该回合中 …", "⟲ Locating that turn …"), Tone::Muted);
        }
        self.prompt_menu = None;
    }

    /// 5 截断此前上下文：模型只看这条消息及其后的上下文，聊天记录和代码不动。
    pub(super) fn prompt_menu_cut_context(&mut self, serve: &mut Serve) {
        if self.prompt_original().is_some() {
            let head: String = self
                .prompt_original()
                .unwrap_or_default()
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(40)
                .collect();
            self.edit_target_head = Some(head);
            self.prompt_timeline_action = PromptTimelineAction::CutContext;
            let id = serve.command("timeline", vec![]);
            self.pending.push((id, Pending::TimelineMenu));
            self.push(t("✂ 定位该消息中 …", "✂ Locating that message …"), Tone::Muted);
        }
        self.prompt_menu = None;
    }

    /// The attached image whose `[图片 #N]` chip covers char index `click_idx` of a line.
    pub(super) fn image_chip_at(&self, full: &str, click_idx: usize) -> Option<String> {
        let chars: Vec<char> = full.chars().collect();
        for img in &self.images {
            let label: Vec<char> = tr!("[图片 #{}]" | "[Image #{}]", img.id).chars().collect();
            let mut start = 0;
            while start + label.len() <= chars.len() {
                if chars[start..start + label.len()] == label[..]
                    && click_idx >= start
                    && click_idx < start + label.len()
                {
                    return Some(img.path.clone());
                }
                start += 1;
            }
        }
        None
    }

    /// The markdown link whose displayed label covers char index `click_idx` of a
    /// line. View lines carry their LinkRefs; the live stream pseudo-line re-parses.
    pub(super) fn link_at(&self, li: usize, full: &str, click_idx: usize) -> Option<String> {
        let refs = match self.chat_lines().get(li) {
            Some(l) => l.links.clone(),
            None => take_links(&self.stream.replace("**", "").replace('`', "")).1,
        };
        if refs.is_empty() {
            return None;
        }
        link_label_ranges(full, &refs)
            .into_iter()
            .find(|(s, e, _)| click_idx >= *s && click_idx < *e)
            .map(|(_, _, ri)| refs[ri].target.clone())
    }

    /// Open a markdown link target: http(s) in the system browser, an existing
    /// image path in the system viewer, any other path in the read-only viewer.
    pub(super) fn open_link(&mut self, target: &str) {
        if target.starts_with("http://") || target.starts_with("https://") {
            if cfg!(test) {
                self.push(
                    tr!("🔗 打开链接 {target}" | "🔗 Opening link {target}"),
                    Tone::Muted,
                );
                return;
            }
            #[cfg(target_os = "macos")]
            let program = "open";
            #[cfg(not(target_os = "macos"))]
            let program = "xdg-open";
            match Command::new(program)
                .arg(target)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(_) => self.push(
                    tr!("🔗 已在浏览器打开：{target}" | "🔗 Opened in the browser: {target}"),
                    Tone::Muted,
                ),
                Err(e) => self.push(
                    tr!("无法打开链接 {target}：{e}" | "Cannot open link {target}: {e}"),
                    Tone::Error,
                ),
            }
        } else if image_path_from_paste(target).is_some() {
            self.open_image(target);
        } else {
            self.open_file_viewer(target);
        }
    }

    /// Map a click in the input box to an image chip, if it lands on one. Uses the same
    /// wrap/scroll math as the draw pass so hits line up with what is on screen.
    pub(super) fn input_image_at(&self, row: u16, column: u16) -> Option<String> {
        if self.images.is_empty() || self.input_area.width == 0 {
            return None;
        }
        let width = Self::input_text_w(self.input_area.width) as usize;
        let layout = self.input_layout(Self::input_text_w(self.input_area.width));
        let visible = self.input_visible();
        let scroll = layout.cursor_row.saturating_sub(visible - 1);
        let text_top = self.input_text_top();
        if row < text_top || column < INPUT_X {
            return None;
        }
        let column = column - INPUT_X;
        let target_row = (row - text_top) as usize + scroll;
        let rendered = self.rendered_input();
        let mut r = 0usize;
        let mut c = 0usize;
        let mut hit = None;
        for (i, ch) in rendered.text.chars().enumerate() {
            if ch == '\n' {
                r += 1;
                c = 0;
                continue;
            }
            let w = display_width(&ch.to_string());
            if c >= width || (c > 0 && c + w > width) {
                r += 1;
                c = 0;
            }
            if r == target_row && (column as usize) >= c && (column as usize) < c + w {
                hit = Some(i);
                break;
            }
            c += w;
        }
        let idx = hit?;
        let (_, _, id) = rendered
            .image_ranges
            .iter()
            .find(|(s, e, _)| idx >= *s && idx < *e)?;
        self.images
            .iter()
            .find(|img| img.id == *id)
            .map(|img| img.path.clone())
    }

    pub(super) fn chat_drag(&mut self, row: u16, column: u16) {
        if self.sel_anchor_pos.is_some() {
            self.sel_end_pos = Some((row, column));
        }
    }

    /// Release: a press+release without movement is a click — but only a
    /// double-click acts (opens chips/paths/viewers, toggles, menus); a single
    /// click just anchors/clears the selection. Anything dragged over is copied
    /// exactly to the system clipboard.
    pub(super) fn chat_release(&mut self, chat_y: u16, row: u16, column: u16) {
        let clicked = self.sel_anchor_pos == Some((row, column));
        let text = self.selected_text(chat_y);
        self.sel_anchor_pos = None;
        self.sel_end_pos = None;
        if clicked {
            // the log window's own top-right button grows/folds that window: it takes the
            // click before anything else in the chat, including the ⚙ row above it
            if let Some(key) = self.task_log_button_at(row, column, chat_y) {
                self.toggle_task_log_expand(&key);
                self.chat_last_click = None;
                return;
            }
            // Background completion notices are single-click disclosures. Resolve the
            // displayed row back to its source even when another turn is folded.
            if let Some((li, _, _)) = self.chat_line_hit(row, column, chat_y)
                && let Some(line) = self.chat_lines().get(li)
                && line.notice && line.call.is_some()
            {
                self.open_line_viewer_quiet(line.source_index);
                self.chat_last_click = None;
                return;
            }
            // a click on a ⚙ sub-agent task row toggles its inline log window
            if let Some(key) = self.task_row_key_at(row, chat_y) {
                self.toggle_task_log(&key);
                self.chat_last_click = None;
                return;
            }
            // the [Copy] button under a finished reply: one click copies that reply
            if let Some((li, _, _)) = self.chat_line_hit(row, column, chat_y)
                && let Some(text) = self.chat_lines().get(li).and_then(|l| l.copy_text.clone())
            {
                match self.copy_to_clipboard(&text) {
                    Ok(()) => self.toast(tr!(
                        "已复制助手回复" | "Copied the assistant reply"
                    )),
                    Err(e) => self.push(tr!("复制失败：{e}" | "Copy failed: {e}"), Tone::Error),
                }
                self.chat_last_click = None;
                return;
            }
            let now = std::time::Instant::now();
            let double = self
                .chat_last_click
                .is_some_and(|(t, r)| r == row && now.duration_since(t).as_millis() < 400);
            self.chat_last_click = Some((now, row));
            if double {
                self.chat_click(row, column, chat_y);
            }
        } else if let Some(text) = text
            && !text.trim().is_empty()
        {
            match self.copy_to_clipboard(&text) {
                Ok(()) => {
                    let n = text.chars().filter(|c| *c != '\n').count();
                    self.toast(tr!(
                        "已复制 {n} 个字符到剪贴板" | "Copied {n} characters to the clipboard"
                    ));
                }
                Err(e) => self.push(tr!("复制失败：{e}" | "Copy failed: {e}"), Tone::Error),
            }
            // the copy also arms "send to input" right where the drag ended: quoting beats
            // copy-paste when the next step is asking about what was selected
            let label = t("发送到输入框", "Send to input");
            let w = (display_width(label) + 4) as u16; // "[ " + label + " ]"
            let right = self.chat_area.x + self.chat_area.width.saturating_sub(w);
            let x = column
                .saturating_add(1)
                .clamp(self.chat_area.x, right.max(self.chat_area.x));
            let y = if row + 1 < self.chat_area.bottom() {
                row + 1
            } else {
                row.saturating_sub(1)
            };
            self.sel_send = Some((
                text,
                Rect {
                    x,
                    y,
                    width: w,
                    height: 1,
                },
            ));
        }
    }

    /// A selection sent to the input box: marked so the model reads it as a quote, not as
    /// the user's own words — inline backticks for one clean line, a `> ` block for the rest
    /// (Markdown's quote conventions; every model knows them).
    pub(super) fn quote_for_input(text: &str) -> String {
        let trimmed = text.trim();
        if !trimmed.contains('`') && !trimmed.contains('\n') && display_width(trimmed) <= 80 {
            format!("`{trimmed}` ")
        } else {
            let mut out = String::new();
            for line in trimmed.split('\n') {
                out.push_str("> ");
                out.push_str(line.trim_end());
                out.push('\n');
            }
            out
        }
    }

    /// The "发送到输入框" click: the quote lands at the end of the draft, cursor after it.
    pub(super) fn send_selection_to_input(&mut self, text: &str) {
        let quote = Self::quote_for_input(text);
        if !self.input.is_empty() && self.input.last().is_some_and(|&c| c != '\n') {
            self.input.push('\n');
        }
        self.input.extend(quote.chars());
        self.cursor = self.input.len();
        self.toast(t("引用已加入输入框", "quote added to the input box"));
    }

    /// The display char index under a screen position in the input box, using the
    /// draw pass's wrap and scroll. Rows above/below clamp to the first/last line;
    /// columns past a line's end land after its last char.
    pub(super) fn input_index_at(&self, row: u16, column: u16) -> usize {
        let layout = self.input_layout(Self::input_text_w(self.input_area.width));
        let total = self.rendered_input().text.chars().count();
        let visible = self.input_visible();
        let scroll = layout.cursor_row.saturating_sub(visible - 1);
        let text_top = self.input_text_top();
        if row < text_top {
            return 0;
        }
        let column = column.saturating_sub(INPUT_X);
        let r = (row - text_top) as usize + scroll;
        let (Some(line), Some(&start)) = (layout.lines.get(r), layout.starts.get(r)) else {
            return total;
        };
        if start > total {
            return total; // the vim ":command" line
        }
        let mut col = 0usize;
        for (i, ch) in line.chars().enumerate() {
            let w = display_width(&ch.to_string());
            if (column as usize) < col + w {
                return start + i;
            }
            col += w;
        }
        (start + line.chars().count()).min(total)
    }

    /// The raw input behind display chars [a, b): paste labels expand to the
    /// full pasted text, so what lands on the clipboard is what would be sent.
    pub(super) fn input_raw_text(&self, a: usize, b: usize) -> String {
        let map = self.rendered_input().display_raw;
        let (a, b) = (a.min(map.len()), b.min(map.len()));
        if a >= b {
            return String::new();
        }
        let (from, to) = (map[a].0, map[b - 1].1);
        self.input[from..to].iter().collect()
    }

    /// Show `text` as a toast for TOAST_MS (replaces any current one). The 1s idle tick redraws,
    /// so it disappears within a second after expiring.
    pub(super) fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), std::time::Instant::now()));
    }

    /// The toast still on screen, if any (expired ones are dropped).
    pub(super) fn live_toast(&mut self) -> Option<&str> {
        if self
            .toast
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed().as_millis() >= TOAST_MS)
        {
            self.toast = None;
        }
        self.toast.as_ref().map(|(t, _)| t.as_str())
    }

    pub(super) fn input_copy(&mut self, text: &str) {
        match self.copy_to_clipboard(text) {
            Ok(()) => {
                let n = text.chars().filter(|c| *c != '\n').count();
                self.toast(tr!(
                    "已复制 {n} 个字符到剪贴板" | "Copied {n} characters to the clipboard"
                ));
            }
            Err(e) => self.push(tr!("复制失败：{e}" | "Copy failed: {e}"), Tone::Error),
        }
    }

    /// Left press in the input box: a second press within 400 ms selects the whole
    /// input and copies it; otherwise it anchors a drag selection.
    /// The text-paste span under a display char index (collapsed label or expanded text),
    /// for the double-click expand/collapse toggle. Image chips are excluded.
    pub(super) fn text_paste_at_display(&self, d: usize) -> Option<usize> {
        let map = self.rendered_input().display_raw;
        let raw = map.get(d)?.0;
        self.pastes
            .iter()
            .position(|p| p.image.is_none() && p.start <= raw && raw < p.end)
    }

    /// The collapsed text paste the cursor rests on (pastes are atomic, so the leading
    /// edge counts as "on" it): Enter expands it and the preview box shows it.
    pub(super) fn cursor_paste(&self) -> Option<usize> {
        self.pastes.iter().position(|p| {
            p.image.is_none() && !p.expanded && self.cursor >= p.start && self.cursor < p.end
        })
    }

    /// Which paste gets the hover/cursor preview box: the cursor's first, else the mouse's.
    pub(super) fn paste_preview(&self) -> Option<usize> {
        if let Some(i) = self.cursor_paste() {
            return Some(i);
        }
        self.paste_hover.filter(|&i| {
            self.pastes
                .get(i)
                .is_some_and(|p| p.image.is_none() && !p.expanded)
        })
    }

    pub(super) fn input_press(&mut self, row: u16, column: u16) {
        let now = std::time::Instant::now();
        let double = self
            .input_last_click
            .is_some_and(|(t, _, _)| now.duration_since(t).as_millis() < 400);
        if double && !self.input.is_empty() {
            self.input_last_click = None;
            self.input_dragging = false;
            // double-click on a pasted-text chip (or its expanded text) toggles it open/shut
            let idx = self.input_index_at(row, column);
            if let Some(pi) = self.text_paste_at_display(idx) {
                self.pastes[pi].expanded = !self.pastes[pi].expanded;
                self.input_sel = None;
                return;
            }
            let total = self.rendered_input().text.chars().count();
            self.input_sel = Some((0, total));
            let text: String = self.input.iter().collect();
            self.input_copy(&text);
            return;
        }
        self.input_last_click = Some((now, row, column));
        let idx = self.input_index_at(row, column);
        self.input_sel = Some((idx, idx));
        self.input_dragging = true;
    }

    pub(super) fn input_drag(&mut self, row: u16, column: u16) {
        let idx = self.input_index_at(row, column);
        if let Some((_, end)) = self.input_sel.as_mut() {
            *end = idx;
        }
    }

    /// Release after a drag copies the covered text; a plain click moves the
    /// cursor there (a click on a paste label lands just before it).
    pub(super) fn input_release(&mut self) {
        self.input_dragging = false;
        let Some((a, b)) = self.input_sel else {
            return;
        };
        let (a, b) = (a.min(b), a.max(b));
        if a == b {
            self.input_sel = None;
            self.cursor = self
                .rendered_input()
                .display_raw
                .get(a)
                .map(|r| r.0)
                .unwrap_or(self.input.len());
            return;
        }
        let text = self.input_raw_text(a, b);
        if !text.trim().is_empty() {
            self.input_copy(&text);
        }
    }
}
