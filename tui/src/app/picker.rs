use super::*;

impl App {
    pub(super) fn cd_to(&mut self, dir: &str, serve: &mut Serve) {
        let id = serve.command("cd", vec![("dir", Value::String(dir.trim().into()))]);
        self.pending.push((id, Pending::Cd));
    }

    pub(super) fn open_cwd_picker(&mut self, dirs: &[String]) {
        self.cwds_cache = dirs.to_vec();
        let mut items: Vec<PickItem> = dirs
            .iter()
            .map(|dir| PickItem {
                group: String::new(),
                id: dir.clone(),
                label: dir.clone(),
                note: String::new(),
                warn: false,
                current: self
                    .serve_cwd
                    .as_ref()
                    .is_some_and(|c| c.to_string_lossy() == dir.as_str()),
            })
            .collect();
        items.push(PickItem {
            group: String::new(),
            id: "__input__".into(),
            label: t("自己输入路径", "Type a path").into(),
            note: t(
                "回车后在输入框里写 /路径 或 ~/路径",
                "Enter, then type /path or ~/path in the input box",
            )
            .into(),
            warn: false,
            current: false,
        });
        self.picker = Some(Picker::new(PickerKind::Cwd, items));
    }

    pub(super) fn accept_picker(&mut self, serve: &mut Serve) {
        let query = self
            .picker
            .as_ref()
            .map(|p| p.query.trim().to_string())
            .unwrap_or_default();
        let cwd_pick = self.picker.as_ref().map(|p| p.kind) == Some(PickerKind::Cwd);
        let picked = self
            .picker
            .as_ref()
            .and_then(|p| p.selected_item().map(|item| (p.kind, item)));
        // the model picker: the level set with ←→ on the row Enter lands on, if any
        let model_effort = self
            .picker
            .as_ref()
            .filter(|p| p.kind == PickerKind::Model)
            .and_then(|p| p.selected_item())
            .and_then(|item| {
                self.picker
                    .as_ref()
                    .and_then(|p| p.effort_pick.get(&item.id).cloned())
            });
        self.picker = None;
        // a path typed in the cwd picker is the directory, not a filter
        if cwd_pick && (starts_path(&query) || query.starts_with('~') || query.starts_with('.')) {
            self.cd_to(&query, serve);
            return;
        }
        if let Some((kind, item)) = picked {
            match kind {
                PickerKind::Model => {
                    if item.id.is_empty() {
                        return; // a "set the key" hint row, not a model
                    }
                    if item.warn {
                        self.push(
                            tr!(
                                "! {} 没有配置 api key" | "! {} has no api key configured",
                                item.id
                            ),
                            Tone::Muted,
                        );
                    }
                    // with the level picked beside it: off sends none
                    let id = serve.command(
                        "set_model",
                        match &model_effort {
                            Some(level) => vec![
                                ("modelId", Value::String(item.id.clone())),
                                ("effort", Value::String(level.clone())),
                            ],
                            None => vec![("modelId", Value::String(item.id.clone()))],
                        },
                    );
                    self.pending.push((id, Pending::Model));
                }
                // zcode's execution-authorization dropdown: one line per mode, the
                // current one marked. Full access goes through its own acknowledgement.
                PickerKind::Mode => match item.id.as_str() {
                    "plan" => {
                        if !self.plan_mode {
                            let id = serve.command("set_plan", vec![("on", Value::Bool(true))]);
                            self.pending.push((id, Pending::Plan));
                        }
                    }
                    "auto" => self.full_access = Some(false),
                    id => {
                        if self.plan_mode {
                            let pid = serve.command("set_plan", vec![("on", Value::Bool(false))]);
                            self.pending.push((pid, Pending::Plan));
                        }
                        let mid =
                            serve.command("set_mode", vec![("mode", Value::String(id.into()))]);
                        self.pending.push((mid, Pending::Mode));
                    }
                },
                PickerKind::HandoffTarget => {
                    // the session is only the first argument: prefill it, Tab offers the rest
                    let full = std::mem::take(&mut self.transfer_full);
                    let run = std::mem::take(&mut self.transfer_run);
                    let mut lead = String::from("/share ");
                    if full {
                        lead.push_str("--full ");
                    }
                    if run {
                        lead.push_str("--run ");
                    }
                    lead.push_str(&self.session_ref(&item.id, &item.id));
                    lead.push(' ');
                    self.input = lead.chars().collect();
                    self.cursor = self.input.len();
                }
                PickerKind::TakeoverSource => {
                    let full = std::mem::take(&mut self.transfer_full);
                    let run = std::mem::take(&mut self.transfer_run);
                    let target = self.session_ref(&item.id, &item.id);
                    self.send_transfer(kind, &target, "", full, run, serve);
                }
                PickerKind::SendTarget => {
                    // the target is fixed; the message still needs typing
                    let lead = format!("/send {} ", self.session_ref(&item.id, &item.id));
                    self.input = lead.chars().collect();
                    self.cursor = self.input.len();
                }
                PickerKind::Orch => {
                    // prefill the standalone command; its arguments complete as usual
                    let lead = format!("/{} ", item.id);
                    self.input = lead.chars().collect();
                    self.cursor = self.input.len();
                }
                PickerKind::Hygiene => {
                    // the refresh after the action reselects this row (threshold: id changes)
                    self.hygiene_keep = Some(item.id.clone());
                    if item.id == "close-all" {
                        let id = serve.command("hygiene_close_all", vec![]);
                        self.pending.push((id, Pending::HygieneAck));
                    } else if item.id == "open-all" {
                        let id = serve.command("hygiene_open_all", vec![]);
                        self.pending.push((id, Pending::HygieneAck));
                    } else if item.id == "snooze" {
                        // ✓ = reminders on: Enter snoozes them; unmarked = off: Enter wakes them
                        let id = serve.command(
                            "hygiene_snooze",
                            vec![("snoozed", Value::Bool(item.current))],
                        );
                        self.pending.push((id, Pending::HygieneAck));
                    } else if let Some(days) = item.id.strip_prefix("threshold:") {
                        self.step_hygiene_threshold(days, true, serve);
                    } else if let Some((kind, name)) = item.id.split_once(':') {
                        let enabled = item.current; // a closed row reopens; an open one closes
                        let id = serve.command(
                            "hygiene_set",
                            vec![
                                ("kind", Value::String(kind.into())),
                                ("name", Value::String(name.into())),
                                ("enabled", Value::Bool(enabled)),
                            ],
                        );
                        self.pending.push((id, Pending::HygieneAck));
                    }
                }
                PickerKind::Storage => match item.id.as_str() {
                    "run:all" => {
                        let id = serve.command(
                            "cleanup_run",
                            vec![("categories", json!(["all"]))],
                        );
                        self.pending.push((id, Pending::StorageDone));
                    }
                    "refresh" => {
                        let id = serve.command("cleanup_plan", vec![]);
                        self.pending.push((id, Pending::StoragePlan));
                    }
                    id if id.starts_with("cat:") => {
                        if !item.warn {
                            let cat = &id[4..];
                            let rid = serve.command(
                                "cleanup_run",
                                vec![("categories", json!([cat]))],
                            );
                            self.pending.push((rid, Pending::StorageDone));
                        }
                    }
                    _ => {}
                },
                PickerKind::IdleActions => match item.id.as_str() {
                    "commit" => self.commit_prompt(serve, COMMIT_PROMPT, Some("/commit".into())),
                    "push" => {
                        let id = serve.command("git_push", vec![]);
                        self.pending.push((id, Pending::GitPush));
                        self.push(
                            t("⇧ git push 推送中 …", "⇧ git push running …"),
                            Tone::Muted,
                        );
                    }
                    "commit-push" => {
                        self.commit_prompt(serve, COMMIT_PUSH_PROMPT, Some("/commit-push".into()))
                    }
                    "commit-push-test" => self.commit_prompt(
                        serve,
                        COMMIT_PUSH_TEST_PROMPT,
                        Some("/commit-push-test".into()),
                    ),
                    "test" => self.commit_prompt(serve, TEST_PROMPT, Some("/test".into())),
                    "review" => self.run_slash("/review", serve),
                    _ => self.commit_prompt(serve, COMMIT_PR_PROMPT, Some("/commit-pr".into())),
                },
                PickerKind::Session => {
                    self.push(
                        tr!("↻ 恢复会话 {} …" | "↻ resuming session {} …", item.id),
                        Tone::Muted,
                    );
                    self.switch_session(Some(item.id));
                }
                PickerKind::Timeline => {
                    if let Ok(entry) = item.id.parse::<u64>() {
                        let id = serve.command("rewind", vec![("entryIndex", Value::from(entry))]);
                        self.pending.push((id, Pending::Rewind));
                        self.push(t("⟲ 回滚中 …", "⟲ Rewinding …"), Tone::Muted);
                    }
                }
                PickerKind::Preset => {
                    let id = serve.command("preset_get", vec![("name", Value::String(item.id))]);
                    self.pending.push((id, Pending::PresetGet));
                }
                PickerKind::Skills => {
                    self.push(
                        tr!(
                            "技能位于 {} · 打开即可阅读/编辑"
                                | "The skill is at {} · open it to read or edit",
                            item.id
                        ),
                        Tone::Muted,
                    );
                }
                PickerKind::Worktree => {
                    // Enter is "go there": the session moves into the worktree
                    self.cd_to(&item.note, serve);
                }
                PickerKind::Permissions => {
                    // selecting a rule shows how to remove it; no accidental action
                    self.push(
                        tr!(
                            "如需移除：/permissions rm {}" | "To remove it: /permissions rm {}",
                            item.id
                        ),
                        Tone::Muted,
                    );
                }
                PickerKind::Find => {
                    // item.id carries "sessionId:entryIndex:current-orphan"
                    let parts: Vec<&str> = item.id.split(':').collect();
                    if parts.len() == 3 {
                        let (sid, entry, cur) = (parts[0], parts[1], parts[2] == "1");
                        if cur {
                            if let Ok(e) = entry.parse::<u64>() {
                                let id = serve.command(
                                    "rewind",
                                    vec![
                                        ("entryIndex", Value::from(e)),
                                        ("include", Value::Bool(true)),
                                    ],
                                );
                                self.pending.push((id, Pending::Rewind));
                                self.push(
                                    t("⟲ 恢复到命中位置 …", "⟲ Restoring to that hit …"),
                                    Tone::Muted,
                                );
                            }
                        } else {
                            self.push(
                                tr!("↻ 恢复会话 {sid} …" | "↻ resuming session {sid} …"),
                                Tone::Muted,
                            );
                            self.switch_session(Some(sid.to_string()));
                        }
                    }
                }
                PickerKind::Cwd => {
                    if item.id == "__input__" {
                        let prefill = if query.is_empty() {
                            "/cd ".to_string()
                        } else {
                            format!("/cd {query}")
                        };
                        self.input = prefill.chars().collect();
                        self.cursor = self.input.len();
                    } else {
                        self.cd_to(&item.id, serve);
                    }
                }
                PickerKind::Command => self.run_slash(&item.id, serve),
                PickerKind::Theme => self.run_slash(&format!("/theme {}", item.id), serve),
                PickerKind::Language => self.run_slash(&format!("/language {}", item.id), serve),
                PickerKind::Trust => self.run_slash(&format!("/trust {}", item.id), serve),
                PickerKind::SnapshotPrune => match item.id.as_str() {
                    "prune" => self.run_slash("/snapshot prune", serve),
                    "never" => {
                        // like /trust's "don't trust": the choice is written, never asked again
                        let id = serve.command(
                            "set_snapshot_ask",
                            vec![("snapshotAsk", Value::Bool(false))],
                        );
                        self.pending.push((id, Pending::SnapshotAsk));
                    }
                    _ => self.push(
                        tr!("已保留 · /snapshot 随时可清" | "Kept · /snapshot prune any time"),
                        Tone::Muted,
                    ),
                },
                PickerKind::History => {
                    if let Ok(index) = item.id.parse::<usize>()
                        && let Some(text) = self.prompt_history.get(index).cloned()
                    {
                        self.restore_prompt(text);
                    }
                }
                PickerKind::NvimBackend => {
                    if let Some(viewer) = self.pending_viewer.take() {
                        if item.id == "internal" {
                            let id = serve.command(
                                "set_nvim_viewer",
                                vec![("mode", Value::String("internal".into()))],
                            );
                            self.pending.push((id, Pending::NvimViewer));
                            self.viewer = Some(viewer);
                        } else if let Some(editor) = self.detect_nvim() {
                            if item.id == "always" {
                                let id = serve.command(
                                    "set_nvim_viewer",
                                    vec![("mode", Value::String("readonly".into()))],
                                );
                                self.pending.push((id, Pending::NvimViewer));
                            }
                            self.launch_nvim(editor, viewer, item.id != "edit");
                        }
                    }
                }
                PickerKind::EditResolution => {
                    if let Some((viewer, edited)) = self.edited.take() {
                        let resolution = match item.id.as_str() {
                            "reprocess" => EditResolution::Reprocess,
                            "correct" => EditResolution::Correct,
                            _ => EditResolution::New,
                        };
                        if let Some(text) = edit_submission(resolution, &viewer.text, &edited) {
                            if self.busy {
                                serve.notify(json!({ "cmd": "interrupt" }));
                            }
                            self.submit_text(serve, text, Vec::new());
                        }
                    }
                }
            }
        }
    }
}
