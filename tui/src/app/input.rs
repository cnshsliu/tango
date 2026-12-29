use super::*;

impl App {
    // ---------- @file expansion ----------

    pub(super) fn at_line_range(raw: &str) -> Option<(String, (usize, usize))> {
        let (path, spec) = raw.rsplit_once('#')?;
        if path.is_empty() {
            return None;
        }
        let spec = spec.strip_prefix('L').unwrap_or(spec);
        let (start, end) = spec.split_once('-').unwrap_or((spec, spec));
        let end = end.strip_prefix('L').unwrap_or(end);
        if start.is_empty()
            || end.is_empty()
            || !start.bytes().all(|b| b.is_ascii_digit())
            || !end.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let start = start.parse::<usize>().ok()?;
        let end = end.parse::<usize>().ok()?;
        (start > 0 && end >= start).then(|| (path.to_string(), (start, end)))
    }

    pub(super) fn expand_at(text: &str, base: Option<&Path>) -> (String, Vec<String>) {
        let chars: Vec<char> = text.chars().collect();
        let mut hits = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            let boundary = i == 0 || chars[i - 1].is_whitespace();
            if boundary && chars[i] == '@' {
                let mut j = i + 1;
                while j < chars.len() && !chars[j].is_whitespace() {
                    j += 1;
                }
                let raw: String = chars[i + 1..j].iter().collect();
                let token = raw.trim_end_matches(|c: char| ")]}.,;:!?\"'".contains(c));
                let resolve = |p: &str| -> String {
                    let pp = Path::new(p);
                    if pp.is_absolute() || base.is_none() {
                        p.to_string()
                    } else {
                        base.unwrap().join(pp).to_string_lossy().into_owned()
                    }
                };
                let (path, range) = if Path::new(token).is_file() || Path::new(token).is_dir() {
                    (resolve(token), None)
                } else if let Some((path, range)) = Self::at_line_range(token) {
                    (resolve(&path), Some(range))
                } else {
                    (resolve(token), None)
                };
                let p = Path::new(&path);
                if !path.is_empty() && (p.is_file() || (p.is_dir() && range.is_none())) {
                    hits.push((i, j, token.to_string(), path, range));
                }
                i = j.max(i + 1);
                continue;
            }
            i += 1;
        }
        let mut warns = Vec::new();
        let mut out = String::new();
        let mut pos = 0;
        for (start, end, token, path, range) in hits {
            out.extend(chars[pos..start].iter());
            pos = end;
            if Path::new(&path).is_dir() {
                out.push_str(&format!("{path}/:\n{}", Self::dir_listing(&path)));
                continue;
            }
            match fs::read_to_string(&path) {
                Ok(body) => {
                    let selected = if let Some((first, last)) = range {
                        let lines: Vec<&str> = body.lines().collect();
                        if first > lines.len() {
                            warns.push(tr!(
                                "@{token}：第 {first} 行超出文件长度 {}"
                                    | "@{token}: line {first} exceeds file length {}",
                                lines.len()
                            ));
                            out.extend(chars[start..end].iter());
                            continue;
                        }
                        lines[first - 1..last.min(lines.len())].join("\n")
                    } else {
                        body
                    };
                    let clipped: String = selected.chars().take(AT_FILE_CAP).collect();
                    let tail = if selected.chars().count() > AT_FILE_CAP {
                        "\n…[truncated]"
                    } else {
                        ""
                    };
                    out.push_str(&format!("{token}:\n{clipped}{tail}"));
                }
                Err(e) => {
                    warns.push(format!("@{token}: {e}"));
                    out.extend(chars[start..end].iter());
                }
            }
        }
        out.extend(chars[pos..].iter());
        (out, warns)
    }

    /// one-level directory listing for @dir references; heavy machine dirs stay out of prompts
    pub(super) fn dir_listing(path: &str) -> String {
        const SKIP: [&str; 4] = [".git", "node_modules", "target", "dist"];
        let mut entries: Vec<(String, bool)> = fs::read_dir(path)
            .map(|rd| {
                rd.flatten()
                    .map(|e| {
                        let name = e.file_name().to_string_lossy().to_string();
                        let is_dir = e.path().is_dir();
                        (name, is_dir)
                    })
                    .collect()
            })
            .unwrap_or_default();
        entries.sort();
        let mut out = String::new();
        let mut shown = 0;
        for (name, is_dir) in entries {
            if SKIP.contains(&name.as_str()) {
                continue;
            }
            let line = if is_dir {
                format!("{name}/\n")
            } else {
                format!("{name}\n")
            };
            out.push_str(&line);
            shown += 1;
            if shown >= 200 {
                out.push_str("…[truncated]\n");
                break;
            }
        }
        out
    }

    pub(super) fn replace_input_range(&mut self, start: usize, end: usize, replacement: &[char]) {
        // an edit that touches part of a collapsed paste consumes the whole block,
        // so pasted spans stay atomic instead of silently expanding into raw lines
        let mut start = start;
        let mut end = end;
        while let Some(index) = self
            .pastes
            .iter()
            .position(|paste| paste.start < end && paste.end > start)
        {
            let paste = self.pastes.remove(index);
            start = start.min(paste.start);
            end = end.max(paste.end);
        }
        let old_len = end - start;
        let new_len = replacement.len();
        self.pastes.retain_mut(|paste| {
            if paste.end <= start {
                return true;
            }
            if paste.start >= end {
                if new_len >= old_len {
                    let delta = new_len - old_len;
                    paste.start += delta;
                    paste.end += delta;
                } else {
                    let delta = old_len - new_len;
                    paste.start -= delta;
                    paste.end -= delta;
                }
                return true;
            }
            false
        });
        self.input.splice(start..end, replacement.iter().copied());
        if self.cursor >= end {
            if new_len >= old_len {
                self.cursor += new_len - old_len;
            } else {
                self.cursor -= old_len - new_len;
            }
        } else if self.cursor > start {
            self.cursor = start + new_len;
        }
    }

    pub(super) fn insert_char(&mut self, c: char) {
        // typing into an empty box steps the open /queue manager aside: its row keys
        // (d/e/a/c…) must not eat a draft, and the collapsed count line is the state a
        // draft-in-progress implies
        if self.queue_manage && self.input.is_empty() {
            self.queue_manage = false;
            self.queue_buttons.clear();
        }
        // a separator (space/newline) after a just-typed existing-image path collapses
        // that token into an attachment chip — covers terminals without bracketed paste
        if (c == ' ' || c == '\n')
            && let Some(cut) = self.typed_image_token_start()
        {
            let path: String = self.input[cut..self.cursor].iter().collect();
            self.insert_image_paste_at(path, cut);
            self.insert_char(c);
            return;
        }
        let cursor = self.cursor;
        self.replace_input_range(cursor, cursor, &[c]);
    }

    pub(super) fn insert_paste(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        // a pasted image (the terminal drops clipboard images to a temp file and pastes
        // its path) becomes a clickable chip, not a wall of path text
        if let Some(path) = image_path_from_paste(&text) {
            self.insert_image_paste(path);
            return;
        }
        let chars: Vec<char> = text.chars().collect();
        if chars.is_empty() {
            return;
        }
        if !text.contains('\n') && chars.len() <= 200 {
            let cursor = self.cursor;
            self.replace_input_range(cursor, cursor, &chars);
            return;
        }
        let start = self.cursor;
        let end = start + chars.len();
        let extra_lines = text.lines().count().saturating_sub(1);
        self.replace_input_range(start, start, &chars);
        if chars.last() != Some(&'\n') {
            self.insert_char('\n');
        }
        let hidden_end = if chars.last() == Some(&'\n') {
            end - 1
        } else {
            end
        };
        self.pastes.push(PastedSpan {
            start,
            end: hidden_end,
            id: self.next_paste,
            extra_lines,
            image: None,
            expanded: false,
        });
        self.next_paste += 1;
    }

    /// Attach a pasted image: the raw input keeps the path (so copy/edit see real text),
    /// but the span renders as a `[图片 #N]` chip and rides the next prompt as an upload.
    /// Char index where an existing-image-path token ends at the cursor begins,
    /// or None when the text right before the cursor isn't such a token.
    pub(super) fn typed_image_token_start(&self) -> Option<usize> {
        // right after a chip span the "token" is already collapsed text — recursing
        // here would re-chip the span forever (stack overflow)
        if self.pastes.iter().any(|p| p.end == self.cursor) {
            return None;
        }
        let mut start = self.cursor;
        while start > 0 && !self.input[start - 1].is_whitespace() {
            start -= 1;
        }
        if start == self.cursor {
            return None;
        }
        let token: String = self.input[start..self.cursor].iter().collect();
        image_path_from_paste(&token).map(|_| start)
    }

    /// insert_image_paste, but inserting at an arbitrary position (typed-token collapse)
    pub(super) fn insert_image_paste_at(&mut self, path: String, at: usize) {
        let id = self.next_image;
        self.next_image += 1;
        self.images.push(ImageAttachment {
            id,
            path: path.clone(),
        });
        let chars: Vec<char> = path.chars().collect();
        let end = at + chars.len();
        self.replace_input_range(at, end, &chars);
        self.pastes.push(PastedSpan {
            start: at,
            end,
            id: self.next_paste,
            extra_lines: 0,
            image: Some(id),
            expanded: false,
        });
        self.next_paste += 1;
        self.cursor = end;
        self.push(
            tr!("▣ 已附加图片 #{id} · 双击 [图片 #{id}] 查看 · 随下一条消息发送" | "▣ Image #{id} attached · double-click [Image #{id}] to view · goes with the next message"),
            Tone::Muted,
        );
    }

    pub(super) fn insert_image_paste(&mut self, path: String) {
        let id = self.next_image;
        self.next_image += 1;
        self.images.push(ImageAttachment {
            id,
            path: path.clone(),
        });
        let chars: Vec<char> = path.chars().collect();
        let start = self.cursor;
        self.replace_input_range(start, start, &chars);
        let end = start + chars.len();
        self.pastes.push(PastedSpan {
            start,
            end,
            id: self.next_paste,
            extra_lines: 0,
            image: Some(id),
            expanded: false,
        });
        self.next_paste += 1;
        self.push(
            tr!("▣ 已附加图片 #{id} · 双击 [图片 #{id}] 查看 · 随下一条消息发送" | "▣ Image #{id} attached · double-click [Image #{id}] to view · goes with the next message"),
            Tone::Muted,
        );
    }

    /// Build the outgoing prompt from the input: image chips become `[图片 #N]` markers
    /// in the text and their paths collect into the upload list (in chip order).
    pub(super) fn take_submission(&self) -> (String, Vec<String>) {
        let mut pastes = self.pastes.clone();
        pastes.sort_by_key(|p| p.start);
        let mut text = String::new();
        let mut images = Vec::new();
        let mut raw = 0;
        for p in pastes {
            while raw < p.start {
                text.push(self.input[raw]);
                raw += 1;
            }
            if let Some(id) = p.image {
                text.push_str(&tr!("[图片 #{id}]" | "[Image #{id}]"));
                if let Some(img) = self.images.iter().find(|i| i.id == id) {
                    images.push(img.path.clone());
                }
            } else {
                while raw < p.end {
                    text.push(self.input[raw]);
                    raw += 1;
                }
            }
            raw = p.end;
        }
        while raw < self.input.len() {
            text.push(self.input[raw]);
            raw += 1;
        }
        // last-resort sweep: bare existing-image tokens that never hit a chip path
        // (typed without a trailing separator, odd terminals) still upload — the model
        // should never see a raw local path for an image that exists
        let mut swept = String::new();
        for token in text.split_inclusive(|c: char| c == ' ' || c == '\n') {
            let trimmed = token.trim_end();
            if let Some(path) = image_path_from_paste(trimmed)
                && !images.contains(&path)
            {
                let sep = &token[trimmed.len()..];
                swept.push_str(&tr!("[图片 {}]{sep}" | "[Image {}]{sep}", images.len() + 1));
                images.push(path);
            } else {
                swept.push_str(token);
            }
        }
        // a leading file path is a prompt about that file, never a slash command
        if let Some(prompt) = file_prompt(&swept) {
            swept = prompt;
        }
        (swept, images)
    }

    pub(super) fn clear_input(&mut self) {
        self.input.clear();
        self.pastes.clear();
        self.cursor = 0;
        self.popup = None;
        self.history_nav = None;
        self.history_draft = None;
    }

    pub(super) fn backspace_input(&mut self) {
        if let Some(paste) = self
            .pastes
            .iter()
            .find(|paste| paste.end == self.cursor && !paste.expanded)
            .copied()
        {
            self.replace_input_range(paste.start, paste.end, &[]);
        } else if self.cursor > 0 {
            let cursor = self.cursor;
            self.replace_input_range(cursor - 1, cursor, &[]);
        }
    }

    pub(super) fn delete_input(&mut self) {
        if let Some(paste) = self
            .pastes
            .iter()
            .find(|paste| paste.start == self.cursor && !paste.expanded)
            .copied()
        {
            self.replace_input_range(paste.start, paste.end, &[]);
        } else if self.cursor < self.input.len() {
            let cursor = self.cursor;
            self.replace_input_range(cursor, cursor + 1, &[]);
        }
    }

    pub(super) fn move_input_cursor(&mut self, left: bool) {
        self.cursor = if left {
            self.pastes
                .iter()
                .find(|paste| paste.end == self.cursor && !paste.expanded)
                .map_or(self.cursor.saturating_sub(1), |paste| paste.start)
        } else {
            self.pastes
                .iter()
                .find(|paste| paste.start == self.cursor && !paste.expanded)
                .map_or(min(self.cursor + 1, self.input.len()), |paste| paste.end)
        };
    }

    pub(super) fn rendered_input(&self) -> RenderedInput {
        let mut pastes = self.pastes.clone();
        pastes.sort_by_key(|paste| paste.start);
        let mut text = String::new();
        let mut positions = vec![0; self.input.len() + 1];
        let mut image_ranges = Vec::new();
        let mut display_raw = Vec::new();
        let mut raw = 0;
        let mut display = 0;
        for paste in pastes {
            while raw < paste.start {
                positions[raw] = display;
                display_raw.push((raw, raw + 1));
                text.push(self.input[raw]);
                raw += 1;
                display += 1;
            }
            positions[raw] = display;
            // an expanded text paste shows its raw text in full, not the chip label
            if paste.image.is_none() && paste.expanded {
                while raw < paste.end {
                    positions[raw] = display;
                    display_raw.push((raw, raw + 1));
                    text.push(self.input[raw]);
                    raw += 1;
                    display += 1;
                }
                positions[raw] = display;
                continue;
            }
            let label = if let Some(id) = paste.image {
                tr!("[图片 #{id}]" | "[Image #{id}]")
            } else if paste.extra_lines > 0 {
                tr!(
                    "[粘贴文本 #{} · 另 {} 行]" | "[Pasted text #{} +{} lines]",
                    paste.id,
                    paste.extra_lines
                )
            } else {
                tr!("[粘贴文本 #{}]" | "[Pasted text #{}]", paste.id)
            };
            let label_start = display;
            display += label.chars().count();
            for _ in label.chars() {
                display_raw.push((paste.start, paste.end));
            }
            text.push_str(&label);
            if let Some(id) = paste.image {
                image_ranges.push((label_start, display, id));
            }
            while raw < paste.end {
                positions[raw] = display;
                raw += 1;
            }
            positions[raw] = display;
        }
        while raw < self.input.len() {
            positions[raw] = display;
            display_raw.push((raw, raw + 1));
            text.push(self.input[raw]);
            raw += 1;
            display += 1;
        }
        positions[self.input.len()] = display;
        RenderedInput {
            text,
            cursor: positions[self.cursor],
            image_ranges,
            display_raw,
        }
    }

    pub(super) fn input_layout(&self, width: u16) -> InputLayout {
        let rendered = self.rendered_input();
        let width = width.max(1) as usize;
        let mut lines = vec![String::new()];
        let mut starts = vec![0usize];
        let mut row = 0;
        let mut col = 0;
        let mut cursor = None;
        for (index, c) in rendered.text.chars().enumerate() {
            if c == '\n' {
                starts.push(index + 1);
                if index == rendered.cursor {
                    cursor = Some(if col >= width {
                        (row + 1, 0)
                    } else {
                        (row, col)
                    });
                }
                lines.push(String::new());
                row += 1;
                col = 0;
                continue;
            }
            let char_width = display_width(&c.to_string());
            if col >= width || (col > 0 && col + char_width > width) {
                lines.push(String::new());
                starts.push(index);
                row += 1;
                col = 0;
            }
            if index == rendered.cursor {
                cursor = Some((row, col));
            }
            lines[row].push(c);
            col += char_width;
        }
        let total = rendered.text.chars().count();
        if rendered.cursor == total {
            if col >= width {
                lines.push(String::new());
                starts.push(total);
                row += 1;
                col = 0;
            }
            cursor = Some((row, col));
        }
        let (mut cursor_row, mut cursor_col) = cursor.unwrap_or((row, col));
        if let Some(command) = &self.vim_command {
            let command_line = format!(":{command}");
            cursor_col = display_width(&command_line);
            lines.push(command_line);
            starts.push(usize::MAX); // never part of the input text
            cursor_row = lines.len() - 1;
        }
        InputLayout {
            lines,
            starts,
            cursor_row,
            cursor_col,
        }
    }
}
