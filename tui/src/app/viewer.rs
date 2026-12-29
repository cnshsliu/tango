use super::*;

impl App {
    /// Open an image in the system viewer (macOS Preview / xdg-open). The TUI shows a
    /// chip; clicking it is the deliberate "let me see it" gesture.
    pub(super) fn open_image(&mut self, path: &str) {
        if cfg!(test) {
            self.push(
                tr!("▣ 打开图片 {path}" | "▣ Opening image {path}"),
                Tone::Muted,
            );
            return;
        }
        #[cfg(target_os = "macos")]
        let program = "open";
        #[cfg(not(target_os = "macos"))]
        let program = "xdg-open";
        match Command::new(program)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => self.push(
                tr!("▣ 已用系统查看器打开图片：{path}"
                    | "▣ Opened the image in the system viewer: {path}"),
                Tone::Muted,
            ),
            Err(e) => self.push(
                tr!("无法打开图片 {path}：{e}" | "Cannot open image {path}: {e}"),
                Tone::Error,
            ),
        }
    }

    /// Open a directory in the system file manager: Finder on macOS, Explorer on
    /// Windows, xdg-open elsewhere.
    pub(super) fn open_dir(&mut self, path: &str) {
        if cfg!(test) {
            self.push(
                tr!("📂 打开目录 {path}" | "📂 Opening directory {path}"),
                Tone::Muted,
            );
            return;
        }
        #[cfg(target_os = "macos")]
        let program = "open";
        #[cfg(target_os = "windows")]
        let program = "explorer";
        #[cfg(all(unix, not(target_os = "macos")))]
        let program = "xdg-open";
        match Command::new(program)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => self.push(
                tr!("📂 已在文件管理器打开：{path}" | "📂 Opened in the file manager: {path}"),
                Tone::Muted,
            ),
            Err(e) => self.push(
                tr!("无法打开目录 {path}：{e}" | "Cannot open directory {path}: {e}"),
                Tone::Error,
            ),
        }
    }

    pub(super) fn open_file_viewer(&mut self, path: &str) {
        // directories open in the system file manager, never as text
        if std::path::Path::new(path).is_dir() {
            self.open_dir(path);
            return;
        }
        let trimmed = path.trim_end_matches(|c: char| ".,;:!?\"')]".contains(c));
        let line_free = trimmed.trim_end_matches(|c: char| c.is_ascii_digit() || c == ':');
        let candidate = std::path::Path::new(line_free);
        let target = if candidate.is_file() {
            line_free
        } else {
            trimmed
        };
        // images open in the system viewer, never as binary "text" in the viewer
        if image_path_from_paste(target).is_some() {
            self.open_image(target);
            return;
        }
        match std::fs::read_to_string(target) {
            Ok(body) => {
                let capped = if body.len() > 200_000 {
                    tr!(
                        "{}\n…[文件过大，仅显示前 200KB]"
                            | "{}\n…[file too large, only the first 200 KB are shown]",
                        body.chars().take(200_000).collect::<String>()
                    )
                } else {
                    body
                };
                self.viewer = Some(Viewer::read_only(
                    tr!("文件 · {target}" | "File · {target}"),
                    capped,
                ));
            }
            Err(e) => self.push(
                tr!("无法读取 {target}：{e}" | "Cannot read {target}: {e}"),
                Tone::Error,
            ),
        }
    }

    /// Single-key dialogs (y/n/a) are unreachable through a CJK IME. While macism
    /// is installed, switch to ABC for the dialog and restore afterwards.
    pub(super) fn ime_for_dialog(&mut self) {
        if cfg!(test) {
            return;
        }
        let Some(cur) = ime_current() else { return };
        if !ime_should_switch(&cur) {
            self.ime_restore = None; // already ABC — nothing to do
            return;
        }
        if ime_switch("com.apple.keylayout.ABC") {
            self.ime_restore = Some(cur);
        }
    }

    pub(super) fn ime_restore_prev(&mut self) {
        if let Some(prev) = self.ime_restore.take()
            && !cfg!(test)
        {
            ime_switch(&prev);
        }
    }

    pub(super) fn viewer_title(line: &ChatLine) -> String {
        let first = line.text.lines().next().unwrap_or("content");
        if first.starts_with(t("❯ [粘贴", "❯ [Pasted")) {
            t("粘贴上下文", "Pasted context").into()
        } else if let Some(tool) = first.strip_prefix("⚙ ") {
            tr!(
                "工具输出 · {}" | "Tool output · {}",
                tool.chars().take(48).collect::<String>()
            )
        } else {
            first.chars().take(64).collect()
        }
    }

    pub(super) fn detect_nvim(&mut self) -> Option<Neovim> {
        self.nvim.get_or_insert_with(crate::nvim::detect).clone()
    }

    pub(super) fn request_viewer(&mut self, viewer: Viewer) {
        let preference = self.nvim_preference.clone();
        match (preference.as_str(), self.detect_nvim()) {
            ("readonly", Some(editor)) => self.launch_nvim(editor, viewer, true),
            ("internal", _) => self.viewer = Some(viewer),
            ("ask", Some(_)) => {
                self.pending_viewer = Some(viewer);
                let item = |id: &str, label: &str, note: &str| PickItem {
                    group: String::new(),
                    id: id.into(),
                    label: label.into(),
                    note: note.into(),
                    warn: false,
                    current: false,
                };
                self.picker = Some(Picker::new(
                    PickerKind::NvimBackend,
                    vec![
                        item(
                            "once",
                            t("仅此次使用 Neovim 只读", "View once in Neovim, read-only"),
                            t(
                                "本次打开，下次仍询问",
                                "Opens it this time; asks again next time",
                            ),
                        ),
                        item(
                            "always",
                            t("以后都使用 Neovim 只读", "Always view in Neovim, read-only"),
                            t("保存到配置", "Saved in the config"),
                        ),
                        item(
                            "edit",
                            t("本次使用 Neovim 编辑", "Edit in Neovim this time"),
                            t(
                                "保存后选择如何处理修改",
                                "After saving, choose what to do with the changes",
                            ),
                        ),
                        item(
                            "internal",
                            t("以后都用内置查看器", "Always use the built-in viewer"),
                            t(
                                "存到配置，不启动外部编辑器",
                                "Saved in the config; no external editor is started",
                            ),
                        ),
                    ],
                ));
            }
            _ => self.viewer = Some(viewer),
        }
    }

    pub(super) fn launch_nvim(&mut self, editor: Neovim, viewer: Viewer, read_only: bool) {
        self.picker = None;
        self.pending_viewer = None;
        self.viewer = None;
        self.nvim_request = Some(NvimRequest {
            editor,
            viewer,
            read_only,
            target: NvimTarget::Viewer,
            plain: false,
        });
    }

    /// /editor: generic $VISUAL/$EDITOR round-trip (no nvim-specific flags)
    pub(super) fn edit_draft_generic(&mut self) {
        let program = std::env::var("VISUAL")
            .or_else(|_| std::env::var("EDITOR"))
            .ok()
            .filter(|p| !p.trim().is_empty());
        let Some(program) = program else {
            self.push(
                t(
                    "未设置 $EDITOR/$VISUAL · 设置后重试（/nvim 始终可用）",
                    "$EDITOR/$VISUAL is not set · set one and retry (/nvim always works)",
                ),
                Tone::Muted,
            );
            return;
        };
        let draft: String = self.input.iter().collect();
        self.popup = None;
        self.vim_command = None;
        self.nvim_request = Some(NvimRequest {
            editor: Neovim {
                executable: program,
            },
            viewer: Viewer::new(t("输入草稿", "Input draft"), draft),
            read_only: false,
            target: NvimTarget::Draft,
            plain: true,
        });
    }

    pub(super) fn edit_draft(&mut self) {
        let Some(editor) = self.detect_nvim() else {
            self.push(
                t(
                    "未检测到 Neovim，草稿已保留",
                    "Neovim not found; the draft is kept",
                ),
                Tone::Muted,
            );
            return;
        };
        let draft: String = self.input.iter().collect();
        self.popup = None;
        self.vim_command = None;
        self.nvim_request = Some(NvimRequest {
            editor,
            viewer: Viewer::new(t("输入草稿", "Input draft"), draft),
            read_only: false,
            target: NvimTarget::Draft,
            plain: false,
        });
    }

    pub fn finish_draft_nvim(&mut self, original: &str, edited: impl Into<String>) {
        let edited = edited.into();
        let replacement: Vec<char> = edited.chars().collect();
        let end = self.input.len();
        self.replace_input_range(0, end, &replacement);
        self.cursor = self.input.len();
        self.popup = None;
        self.viewer = None;
        self.push(
            if original == edited {
                t("草稿未修改", "Draft unchanged")
            } else {
                t(
                    "Neovim 草稿已更新 · 尚未发送",
                    "Neovim updated the draft · not sent yet",
                )
            },
            Tone::Muted,
        );
    }

    pub fn nvim_draft_error(&mut self, original: &str, error: String) {
        let replacement: Vec<char> = original.chars().collect();
        let end = self.input.len();
        self.replace_input_range(0, end, &replacement);
        self.cursor = self.input.len();
        self.push(
            tr!("Neovim 启动失败：{error}；草稿已保留"
                | "Neovim failed to start: {error}; the draft is kept"),
            Tone::Error,
        );
    }

    pub fn finish_nvim(&mut self, viewer: Viewer, edited: String, read_only: bool) {
        self.viewer = None;
        if read_only {
            return;
        }
        if viewer.text == edited {
            self.push(t("内容未修改", "Content unchanged"), Tone::Muted);
            return;
        }
        let notice = match viewer.prompt_state {
            Some(PromptState::Running) => t(
                "原内容已提交且仍在处理；选择后将打断当前回合",
                "The original was submitted and is still being processed; choosing interrupts the current turn",
            ),
            Some(PromptState::Completed) => t(
                "原内容已经处理完成；请选择修改后的处理方式",
                "The original has been processed; choose what to do with the edited version",
            ),
            _ => t(
                "内容已修改；请选择后续处理方式",
                "The content was modified; choose what happens next",
            ),
        };
        self.push(notice, Tone::Warning);
        self.edited = Some((viewer, edited));
        let item = |id: &str, label: &str, note: &str| PickItem {
            group: String::new(),
            id: id.into(),
            label: label.into(),
            note: note.into(),
            warn: false,
            current: false,
        };
        self.picker = Some(Picker::new(
            PickerKind::EditResolution,
            vec![
                item(
                    "new",
                    t("作为全新处理", "Process as new"),
                    t("发送修改后的完整内容", "Send the full edited content"),
                ),
                item(
                    "reprocess",
                    t("重新处理", "Process again"),
                    t(
                        "用完整修改稿重做原请求",
                        "Redo the original request with the full edited text",
                    ),
                ),
                item(
                    "correct",
                    t("修正前面的处理", "Correct the earlier result"),
                    t(
                        "只发送原始内容与修改稿的 diff",
                        "Send only the diff between the original and the edited text",
                    ),
                ),
            ],
        ));
    }

    pub fn nvim_error(&mut self, viewer: Viewer, error: String) {
        self.viewer = Some(viewer);
        self.push(
            tr!("Neovim 启动失败：{error}；已回退内置查看器"
                | "Neovim failed to start: {error}; fell back to the built-in viewer"),
            Tone::Error,
        );
    }

    pub(super) fn open_latest_viewer(&mut self) {
        let found = self
            .lines
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, line)| {
                Self::line_viewer_text(line)
                    .map(|output| (Self::viewer_title(line), output, index, line.prompt_state))
            });
        if let Some((title, text, index, state)) = found {
            self.viewer = Some(Viewer::with_source(title, text, index, state));
        }
    }

    pub(super) fn open_transcript(&mut self) {
        let mut text = String::new();
        let mut prompt_rows = Vec::new();
        let mut row = 0;
        for line in self.chat_lines_mode(false) {
            if line.wordmark {
                continue; // decoration, not transcript
            }
            // the transcript is for reading/searching: thinking always in full
            let mut full = (line.tone == Tone::Thinking)
                .then(|| self.lines.get(line.source_index).map(|l| l.text.clone()))
                .flatten()
                .unwrap_or_else(|| line.text.clone());
            // a ⚙ line cut to a brief: the transcript carries the whole call
            if let Some(call) = line.call.as_ref().filter(|c| !full.contains(c.as_str())) {
                for part in call.lines() {
                    full.push_str("\n  $ ");
                    full.push_str(part);
                }
            }
            for (index, part) in full.split('\n').enumerate() {
                if index == 0 && line.prompt_state.is_some() {
                    prompt_rows.push(row);
                }
                text.push_str(part);
                text.push('\n');
                row += 1;
            }
        }
        if !self.stream.is_empty() {
            text.push_str(&self.stream);
        }
        self.viewer = Some(Viewer::transcript(
            "Transcript",
            text.trim_end(),
            prompt_rows,
        ));
    }

    /// Opens a chat line's full output in the viewer. Reports success, so a plain-text
    /// click can fall through to path-click / selection instead of silently doing nothing.
    pub(super) fn open_line_viewer_quiet(&mut self, index: usize) -> bool {
        let found = self.lines.get(index).and_then(|line| {
            Self::line_viewer_text(line)
                .map(|output| (Self::viewer_title(line), output, line.prompt_state))
        });
        match found {
            // a chat line's output is for a quick look (and maybe a copy): always the
            // built-in dialog, never Neovim — ctrl+e still hands it to nvim on demand
            Some((title, text, state)) => {
                self.viewer = Some(Viewer::with_source(title, text, index, state));
                true
            }
            None => false,
        }
    }

    /// What a ⚙ line's viewer shows: the full call (as `$ command`) above its output.
    pub(super) fn line_viewer_text(line: &ChatLine) -> Option<String> {
        match (&line.call, &line.output) {
            (Some(call), Some(out)) if !out.trim().is_empty() => Some(format!("$ {call}\n\n{out}")),
            (Some(call), _) => Some(format!("$ {call}")),
            (None, out) => out.clone(),
        }
    }
}
