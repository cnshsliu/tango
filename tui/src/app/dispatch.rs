use super::*;

impl App {
    /// A parsed serve frame. The types are `tango-client`'s — the same model the ACP adapter and
    /// a desktop face read — so a field's name and meaning are settled in one place.
    pub(super) fn dispatch(&mut self, frame: ServeFrame, serve: &mut Serve) {
        // not `t`: that is the interface-language function
        match frame {
            ServeFrame::Hello(h) => {
                self.keys = Keymap::from_json(Some(&h.keys));
                if self.vim_override.is_none() {
                    // /vim's process-wide choice wins over the persisted config on respawns
                    self.set_vim(h.editor.as_deref() == Some("vim"));
                }
                self.nvim_preference = h.nvim_viewer.unwrap_or_else(|| "ask".into());
                self.theme = Theme::resolve(
                    h.theme.as_deref(),
                    std::env::var("COLORFGBG").ok().as_deref(),
                    crate::termbg::detected(),
                );
                self.mouse = h.mouse.unwrap_or(true);
                // what this session holds; a prompt sent since counts too, from this serve only
                self.session_holds_content = h.holds_content.unwrap_or(true);
                self.prompt_sent = false;
                // a new serve/session starts with its own clean reconciliation gate
                self.background_user_prompted = false;
                self.background_reconcile_pending.clear();
                self.background_reconcile_inflight.clear();
                self.background_ride_uids.clear();
                self.background_reconcile_id = None;
                self.background_retry = None;
                self.background_retry_attempts = 0;
                self.background_wait_prompt = false;
                self.background_reconcile_line = None;
                // the interface language: the setting, unless --language pinned this run
                if !self.language_pinned
                    && let Some(language) =
                        h.language.as_deref().and_then(crate::lang::parse_language)
                {
                    self.language = language;
                    crate::lang::set(language.resolve());
                }
                self.statusline = h.statusline.map(|t| t.to_string());
                self.mouse_capture = Some(self.mouse);
                self.last_tps = None;
                self.model = h.model.unwrap_or_else(|| "?".into());
                self.model_home = h.model_home.unwrap_or_else(|| self.model.clone());
                self.model_group = h.model_group.filter(|g| !g.is_empty());
                self.last_one_shot_model = h.last_one_shot_model.unwrap_or_default();
                // what the session is already doing (a resume included): the badges say so
                self.flow_on = h.flow.unwrap_or(false);
                self.flow_auto = h.flow_level.as_deref() == Some("auto");
                self.flow_model = h.flow_level.as_deref() == Some("auto-model");
                self.discuss_on = h.discuss.unwrap_or(false);
                self.discuss_model_before = h.model_before.filter(|id| !id.is_empty());
                self.discuss_effort_before = h.effort_before.filter(|effort| !effort.is_empty());
                self.model_flash_until = None;
                self.effort = h.effort.unwrap_or_else(|| "off".into());
                self.remember_effort();
                self.efforts = h.efforts;
                self.mode = h.mode.unwrap_or_else(|| "?".into());
                self.plan_mode = h.plan.unwrap_or(false);
                self.serve_cwd = h.cwd.map(Into::into);
                self.load_notes();
                // the standing panel needs the kept ideas, which live in serve
                if self.todo_persist {
                    let id = serve.command("someday", vec![("text", Value::String(String::new()))]);
                    self.pending.push((id, Pending::Someday));
                }
                self.session = short_session(h.session_id.as_deref().unwrap_or("?")).to_string();
                self.session_full = h.session_id.clone().unwrap_or_default();
                self.serve_branch = h.branch.unwrap_or_default();
                self.session_name = h.session_name.unwrap_or_default();
                self.session_alias = h.session_alias.unwrap_or_default();
                // the session's goal as serve has it (a resumed session keeps its badge)
                self.goal_text = h.goal;
                self.user_bubble = h.bubble.unwrap_or(true);
                self.bubble_fill = h.bubble_fill.unwrap_or(false);
                self.animations = h.animations.unwrap_or(true);
                self.ascii = h.ascii.unwrap_or(false);
                crate::clipboard::set_mode(
                    h.clipboard
                        .as_deref()
                        .and_then(crate::clipboard::Mode::parse)
                        .unwrap_or(crate::clipboard::Mode::Auto),
                );
                self.cost = h.total_cost_usd.unwrap_or(0.0);
                self.context_tokens = h.context_tokens.unwrap_or(0);
                self.context_window = h.context_window.unwrap_or(0);
                let n = h.tools.as_array().map_or(0, |a| a.len());
                self.push(
                    tr!("tango serve · 会话 {} · {n} 个工具 · /help · esc/ctrl+c 中断 · /exit 退出" | "tango serve · session {} · {n} tools · /help · esc/ctrl+c interrupt · /exit quits", self.session),
                    Tone::Muted,
                );
                if let Some(prev) = self.nav_back.last() {
                    let short = short_session(prev).to_string();
                    self.push(
                        tr!("← /back 返回会话 {short}" | "← /back returns to session {short}"),
                        Tone::Muted,
                    );
                }
                // once per launch: hello says how many other sessions' tar snapshots sit idle for
                // 7+ days — ask whether to prune (git-snapshot.ts keeps that policy line);
                // "snapshotAsk": false in config.json turns the question off
                if !self.snapshot_asked {
                    self.snapshot_asked = true;
                    let stale = &h.stale_snapshots;
                    let sessions = stale["sessions"].as_u64().unwrap_or(0);
                    // `tango -r` opens the session picker next: that one wins; /snapshot remains
                    if sessions > 0
                        && h.snapshot_ask.unwrap_or(true)
                        && !self.start_picker
                        && self.picker.is_none()
                    {
                        self.ask_snapshot_prune(
                            sessions,
                            stale["bytes"].as_u64().unwrap_or(0),
                            stale["days"].as_u64().unwrap_or(7),
                        );
                    }
                }
                // `tango -r` with no id: pick the session first (Esc in the picker leaves
                // you in the new session that just opened)
                if self.start_picker {
                    self.start_picker = false;
                    self.run_slash("/resume", serve);
                }
                // the Background Center's existing work shows in the badge without a prompt
                // (startup fills history only; reconciliation is not requested here)
                self.request_background_list(serve, false);
                // the idle rule's commit/push labels start from the real state
                self.refresh_git_state(serve);
                // `/cut <prompt>`: the fresh session just said hello — send the prompt it was
                // cut for as that session's first prompt
                if let Some(prompt) = self.cut_prompt.take() {
                    self.submit_text(serve, prompt, Vec::new());
                }
            }
            ServeFrame::Stream(s) => {
                let ev = s.event;
                let d = ev.delta.as_deref().unwrap_or("");
                match ev.kind.as_deref() {
                    Some("text") => {
                        self.stream.push_str(d);
                        self.turn_chars += d.chars().count() as u64;
                        self.output_arrived("text");
                    }
                    Some("thinking") => {
                        self.thinking.push_str(d);
                        self.turn_chars += d.chars().count() as u64;
                        self.output_arrived("thinking");
                    }
                    Some("tool_call_start") => {
                        let id = ev.id.unwrap_or_default();
                        self.running_tools.insert(id.clone());
                        self.push(
                            format!("⚙ {} …", ev.name.as_deref().unwrap_or("?")),
                            Tone::Muted,
                        );
                        if let Some(line) = self.lines.last_mut() {
                            line.tool_id = Some(id);
                        }
                        self.output_arrived("tool_call");
                    }
                    // the arguments of a call the model is still writing are the model's output —
                    // and they are what the running line shows, so a long-running command can
                    // be read (and double-clicked open) before it finishes
                    Some("tool_call_delta") => {
                        let id = ev.id.unwrap_or_default();
                        let piece = ev.delta.as_deref().unwrap_or_default();
                        if !id.is_empty() && !piece.is_empty() {
                            let args = self.tool_args.entry(id.clone()).or_default();
                            args.push_str(piece);
                            let args = args.clone();
                            let name = self
                                .lines
                                .iter()
                                .rposition(|l| l.tool_id.as_deref() == Some(id.as_str()))
                                .and_then(|i| {
                                    self.lines[i].text.split(' ').nth(1).map(String::from)
                                })
                                .unwrap_or_default();
                            if let Some(line) = self
                                .lines
                                .iter_mut()
                                .rfind(|l| l.tool_id.as_deref() == Some(id.as_str()))
                            {
                                line.call = Some(args.clone());
                                if let Ok(input) = serde_json::from_str::<Value>(&args) {
                                    if input.is_object() {
                                        // whole once parseable: the viewer shows the command, not JSON
                                        let full = Self::call_summary(&input);
                                        line.call = Some(full.clone());
                                        line.text =
                                            format!("⚙ {name} {}", fit_call(&full, BRIEF_CHARS));
                                    }
                                }
                            }
                        }
                        self.output_arrived("tool_call");
                    }
                    // a mid-stream transient error on the tknet/ruaara hubs: the attempt that
                    // showed this partial is over and the request goes out again, so what is on
                    // screen for it comes down (see `discard_partial`)
                    Some("reset") => self.discard_partial(),
                    _ => {}
                }
            }
            ServeFrame::Message => self.commit_stream(),
            // a running `task` sub-agent took a step: its live line shows the latest one
            // (`⚙ task explore · 第3步 grep 英智`); the result line replaces it when it ends
            ServeFrame::TaskProgress(tp) => {
                self.last_output = Some(std::time::Instant::now());
                let id = tp.call_id.clone().unwrap_or_default();
                let agent = tp.agent.clone().unwrap_or_else(|| "?".to_string());
                let detail: String = tp
                    .detail
                    .clone()
                    .unwrap_or_default()
                    .chars()
                    .take(80)
                    .collect();
                // The resolved model id, not the group it was picked from. Shown on every step so
                // a failover mid-run changes what the line says without waiting for the result.
                let model = tp.model.as_deref().unwrap_or("").trim().to_string();
                let on = if model.is_empty() {
                    String::new()
                } else {
                    format!(" · {model}")
                };
                let tool = tp.tool.clone().unwrap_or_else(|| "?".to_string());
                // what this frame adds to the task's log; an older server sends only the line
                // updates, whose `tool` ("start" / "model" / a tool name) says the same
                let kind = match tp.kind.as_deref() {
                    Some("start") => TaskLogKind::Start,
                    Some("step") => TaskLogKind::Step,
                    Some("output") => TaskLogKind::Output,
                    Some("text") => TaskLogKind::Text,
                    Some("model") => TaskLogKind::Model,
                    _ => match tool.as_str() {
                        "start" => TaskLogKind::Start,
                        "model" => TaskLogKind::Model,
                        "output" => TaskLogKind::Output,
                        "text" => TaskLogKind::Text,
                        _ => TaskLogKind::Step,
                    },
                };
                // the task's log key: its host-assigned id (concurrent tasks of one agent stay
                // apart), else the tool call id, else the agent name
                let key = tp
                    .task_id
                    .clone()
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!id.is_empty()).then(|| id.clone()))
                    .unwrap_or_else(|| format!("agent:{agent}"));
                let step = tp.step.unwrap_or(0);
                let text = match kind {
                    TaskLogKind::Start => model.clone(),
                    TaskLogKind::Model => {
                        let d = tp.detail.clone().unwrap_or_default();
                        if d.is_empty() { model.clone() } else { d }
                    }
                    TaskLogKind::Step => tp
                        .log
                        .clone()
                        .unwrap_or_else(|| tp.detail.clone().unwrap_or_default()),
                    TaskLogKind::Output | TaskLogKind::Text => tp.log.clone().unwrap_or_default(),
                };
                let text = clean_task_log_text(&text);
                let meaningful = match kind {
                    TaskLogKind::Start | TaskLogKind::Model => true,
                    _ => !text.trim().is_empty(),
                };
                if meaningful {
                    let entry = TaskLogEntry {
                        kind,
                        tool: if kind == TaskLogKind::Text {
                            "text".to_string()
                        } else {
                            tool.clone()
                        },
                        step,
                        text: text.clone(),
                    };
                    self.push_task_log(&key, agent.clone(), entry);
                }
                if tp.background {
                    // A detached run's stage belongs to the Background Center, never to a
                    // foreground ⚙ line: record the latest stage under the child session id.
                    let stage = match kind {
                        TaskLogKind::Start => Some(
                            tr!("启动{on}" | "starting{on}")
                                .trim_start()
                                .to_string(),
                        ),
                        TaskLogKind::Step => Some(
                            tr!(
                                "第{}步 {} {}" | "step {} {} {}",
                                step,
                                tool,
                                detail
                            )
                            .trim_end()
                            .to_string(),
                        ),
                        TaskLogKind::Model => {
                            let d = tp.detail.clone().unwrap_or_default();
                            Some(if d.is_empty() { model.clone() } else { d })
                        }
                        TaskLogKind::Text => text
                            .lines()
                            .next()
                            .map(|line| line.chars().take(60).collect::<String>())
                            .filter(|s| !s.trim().is_empty()),
                        TaskLogKind::Output => None,
                    };
                    let map_key = tp
                        .session_id
                        .clone()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| key.clone());
                    let prog = self.background_progress.entry(map_key).or_default();
                    prog.agent = agent.clone();
                    prog.task_id = key.clone();
                    if let Some(stage) = stage {
                        prog.stage = stage;
                    }
                }
                // Background runs also keep their launch row alive: the parent's tool call
                // line (matched by callId) shows the latest step and can open the same inline
                // log window; without a callId they leave chat lines alone.
                if !tp.background || !id.is_empty() {
                // the ⚙ line every task runs on: by tool call id when the host sends it,
                // else an unclaimed ⚙ row for that agent (or the one already bound to this
                // task), so two concurrent runs of one agent never share a row
                let matches = |l: &ChatLine| {
                    if !id.is_empty() {
                        l.tool_id.as_deref() == Some(id.as_str())
                            || l.task_id.as_deref() == Some(id.as_str())
                            || l.task_id.as_deref() == Some(key.as_str())
                    } else {
                        let matches_agent =
                            l.text == "⚙ task …" || l.text.starts_with(&format!("⚙ task {agent}"));
                        matches_agent
                            && (tp.task_id.is_none()
                                || l.task_id.is_none()
                                || l.task_id.as_deref() == Some(key.as_str()))
                    }
                };
                // Without callId, pending `⚙ task …` rows in this turn are claimed in call
                // order (oldest first); an already-named agent row is claimed newest-first.
                let turn_start = self
                    .lines
                    .iter()
                    .rposition(|l| l.prompt_state.is_some())
                    .unwrap_or(0);
                let at = if id.is_empty() && tp.task_id.is_some() {
                    self.lines
                        .iter()
                        .enumerate()
                        .skip(turn_start)
                        .find(|(_, l)| l.text == "⚙ task …" && matches(l))
                        .map(|(i, _)| i)
                        .or_else(|| {
                            self.lines
                                .iter()
                                .enumerate()
                                .rev()
                                .find(|(_, l)| matches(l))
                                .map(|(i, _)| i)
                        })
                } else {
                    self.lines
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(_, l)| matches(l))
                        .map(|(i, _)| i)
                };
                if let Some(line) = at.and_then(|i| self.lines.get_mut(i)) {
                    // Provisional launch rows (background task receipts) carried the call id;
                    // once progress arrives the row binds to the child's real task id so its
                    // inline log and later frames share one key.
                    line.task_id = Some(key);
                    // output/text frames only grow the log: the live line keeps showing steps
                    if kind != TaskLogKind::Output && kind != TaskLogKind::Text {
                        let text = if kind == TaskLogKind::Start {
                            // the first frame: the child is about to run, no step yet
                            tr!("⚙ task {agent}{on} · 启动" | "⚙ task {agent}{on} · starting")
                        } else {
                            tr!(
                                "⚙ task {agent}{on} · 第{}步 {} {}"
                                    | "⚙ task {agent}{on} · step {} {} {}",
                                step,
                                tool,
                                detail
                            )
                        };
                        line.text = text.trim_end().to_string();
                    }
                }
                }
            }
            // chat-line notices from serve (warnings, goal/subtask status) — never part of a stream
            // serve found trust-gated keys in an undecided project: ask once
            ServeFrame::TrustRequest(tr) => {
                let root = tr.root.unwrap_or_else(|| "?".into());
                // trust matters more than the launch-time snapshot question: that one steps aside
                if self
                    .picker
                    .as_ref()
                    .is_some_and(|p| p.kind == PickerKind::SnapshotPrune)
                {
                    self.picker = None;
                }
                if self.picker.is_none() {
                    self.ask_trust(&root, &tr.keys, &tr.files);
                } else {
                    self.push(
                        tr!("项目 {root} 的配置待信任 · /trust 处理"
                            | "The config of {root} is waiting to be trusted · /trust"),
                        Tone::Muted,
                    );
                }
            }
            ServeFrame::Steered(st) => {
                // the new sentence continues the turn: what already streamed stays, and the
                // sentence is its own user line under that work
                self.commit_stream();
                for line in &mut self.lines {
                    if line.prompt_state == Some(PromptState::Running) {
                        line.prompt_state = Some(PromptState::Completed);
                    }
                }
                let text = st.display.or(st.text).unwrap_or_default();
                self.push_user(&text);
                if let Some(line) = self.lines.last_mut() {
                    line.prompt_state = Some(PromptState::Running);
                }
                self.turn_begun();
            }
            ServeFrame::Predict(p) => {
                // the choices panel carries them, whatever their number (see `show_predictions`)
                if self.permission.is_some() || self.picker.is_some() || self.viewer.is_some() {
                    return;
                }
                self.show_predictions(p.options);
            }
            ServeFrame::Notice(n) => {
                if n.goal_cleared == Some(true) {
                    self.goal_text = None;
                }
                if let Some(tokens) = n.context_tokens {
                    self.context_tokens = tokens;
                }
                if let Some(window) = n.context_window {
                    self.context_window = window;
                }
                if let Some(id) = n.one_shot_model.filter(|id| !id.is_empty()) {
                    self.last_one_shot_model = id;
                }
                // Accepting /discuss is a prompt, not a Discuss command result. Serve sends the
                // restored session state on this notice before the implementation turn begins.
                if let Some(on) = n.discuss {
                    self.discuss_on = on;
                    if !on {
                        self.discuss_model_before = None;
                        self.discuss_effort_before = None;
                    }
                }
                if let Some(mode) = n.mode.filter(|mode| !mode.is_empty()) {
                    self.mode = mode;
                }
                if let Some(effort) = n.effort {
                    self.effort = effort;
                    self.remember_effort();
                }
                if let Some(efforts) = n.efforts {
                    self.efforts = efforts;
                }
                if let Some(id) = n.model.filter(|id| !id.is_empty()) {
                    self.display_model(id);
                    self.model_flash_until =
                        Some(std::time::Instant::now() + std::time::Duration::from_secs(4));
                }
                if let Some(text) = n.text {
                    let from = self.lines.len();
                    let tone = if text.starts_with("⑂ subagent ") {
                        Tone::Subagent
                    } else {
                        Tone::Muted
                    };
                    self.push(text, tone);
                    for line in &mut self.lines[from..] {
                        line.notice = true;
                    }
                    self.jump_to_bottom();
                }
            }
            ServeFrame::ToolResult(tr) => {
                self.last_output = Some(std::time::Instant::now());
                let id = tr.call.id.unwrap_or_default();
                if !id.is_empty() {
                    self.tool_args.remove(&id);
                    self.running_tools.remove(&id);
                }
                let name = tr.call.name.as_deref().unwrap_or("?");
                let (summary, call) = Self::call_brief(&tr.call.input);
                let ms = tr.ms.unwrap_or(0);
                let ok = !tr.is_error;
                let interrupted = !ok && Self::interrupted_output(tr.output.as_deref());
                // a failed call is one warning-colored line like an interrupted one: the
                // output stays behind double-click / ctrl+o instead of a red block
                let style = if ok { Tone::Muted } else { Tone::Warning };
                let full = tr.output.as_deref().map(|s| {
                    let mut out = String::new();
                    for line in s.lines().take(200) {
                        out.push_str(line);
                        out.push('\n');
                    }
                    out.truncate(out.trim_end().len());
                    out
                });
                let note = if ok {
                    ""
                } else if interrupted {
                    t(" · 已中断", " · interrupted")
                } else {
                    t(" · 出错 · 双击查看", " · failed · double-click to view")
                };
                let text = format!("⚙ {name} {summary} · {ms}ms{note}");
                // A detached `task` launch row is already frozen by its quick launch receipt,
                // but its live progress keeps arriving afterwards. Remember the call id on the
                // row so those later progress frames can find and update it.
                let bg_task_row = name == "task"
                    && tr.call.input.get("background").and_then(Value::as_bool) == Some(true);
                // freeze the RUNNING line into its summary in place: one line per call,
                // and the animation settles exactly where it played. A result without
                // a seen start (resumed session) still appends a line.
                let hit = self
                    .lines
                    .iter()
                    .rposition(|l| !id.is_empty() && l.tool_id.as_deref() == Some(id.as_str()));
                let frame = Some((format!("⚙ {name} "), format!(" · {ms}ms{note}")));
                if let Some(i) = hit {
                    let line = &mut self.lines[i];
                    line.text = text;
                    line.tone = style;
                    line.output = full;
                    line.tool_id = None;
                    line.call = Some(call);
                    line.frame = frame;
                    if bg_task_row && !id.is_empty() {
                        line.task_id = Some(id.clone());
                    }
                } else {
                    self.push_tool(text, style, full);
                    if let Some(line) = self.lines.last_mut() {
                        line.call = Some(call);
                        line.frame = frame;
                        if bg_task_row && !id.is_empty() {
                            line.task_id = Some(id.clone());
                        }
                    }
                }
            }
            ServeFrame::SecretRequest(sr) => {
                let name = sr.name.unwrap_or_default();
                if !tango_core::env_file::is_valid_env_name(&name) {
                    if let Some(req) = sr.request {
                        serve.notify(json!({ "cmd": "secret_answer", "request": req, "value": Value::Null }));
                    }
                    self.push(
                        tr!("安全输入：服务端要的变量名无效（{name}）" | "Secret prompt: the server asked for an invalid variable name ({name})"),
                        Tone::Error,
                    );
                } else {
                    self.push(
                        tr!(
                            "🔒 需要 {name}：请在下面的掩码输入里填写（值不回显、不写入记录）" |
                            "🔒 {name} is needed: type it in the masked prompt below (hidden, never logged)",
                            name = name
                        ),
                        Tone::Warning,
                    );
                    self.secret = Some(SecretPrompt {
                        request: sr.request,
                        name,
                        prompt: sr.prompt.unwrap_or_default(),
                        value: String::new(),
                    });
                    self.ime_for_dialog();
                }
            }
            ServeFrame::PermissionRequest(pr) => {
                let name = pr.call.name.unwrap_or_else(|| "?".into());
                let detail = Self::call_summary(&pr.call.input);
                let reason = pr.reason.unwrap_or_default();
                self.push(format!("? {name}: {reason}"), Tone::Warning);
                self.permission = Some(Permission {
                    request: pr.request.unwrap_or(0),
                    name,
                    detail,
                    reason,
                    brief: pr.brief.unwrap_or_default(),
                    rules: pr.rules,
                });
                self.perm_scroll = 0;
                self.ime_for_dialog(); // y/n/a need a roman keyboard through a CJK IME
            }
            ServeFrame::TurnEnd(te) => {
                self.running_tools.clear();
                self.tool_args.clear();
                // an automatic background-result turn has no user prompt of its own to time
                if self.background_reconcile_id.is_none() {
                    self.turn_finished();
                }
                if let Some(id) = te.model.filter(|id| !id.is_empty()) {
                    let home = self.model_home == id;
                    self.display_model(id);
                    if home {
                        self.model_flash_until = None;
                    }
                }
                // A fallback may have produced the answer while the footer already shows
                // the home model. Quiet calls and untimed frames are not new samples.
                if te.main == Some(true)
                    && let Some(seconds) = te.seconds
                {
                    self.last_tps = te
                        .usage_output
                        .filter(|&n| n > 0 && seconds.is_finite() && seconds > 0.0)
                        .filter(|_| te.model_id.as_deref() == Some(self.model.as_str()))
                        .map(|n| n as f64 / seconds)
                        .filter(|v| v.is_finite());
                }
                if let Some(c) = te.total_cost_usd {
                    self.cost = c;
                }
                if let Some(c) = te.total_cost_cny {
                    self.cost_cny = Some(c);
                }
                if let Some(p) = te.cost_priced {
                    self.cost_priced = p;
                }
                if let Some(r) = te.cny_rate {
                    self.cny_rate = r;
                }
                if let Some(v) = te.turn_cost_usd {
                    self.turn_cost_usd = v;
                }
                if let Some(v) = te.turn_cost_cny {
                    self.turn_cost_cny = Some(v);
                }
                self.context_tokens = te
                    .context_tokens
                    .or(te.usage_input)
                    .unwrap_or(self.context_tokens);
                self.context_window = te.context_window.unwrap_or(self.context_window);
            }
            ServeFrame::BtwStream(bs) => {
                let btw_title = self.btw_title.clone();
                if self.btw_id == bs.id
                    && let Some(viewer) = self.viewer.as_mut()
                    && btw_title.as_deref() == Some(viewer.title.as_str())
                {
                    match bs.event.kind.as_deref() {
                        Some("text") => viewer
                            .text
                            .push_str(bs.event.delta.as_deref().unwrap_or("")),
                        // side questions share the transport's hub retry (serve_ask.rs forwards
                        // every non-done event): the partial is void, show only the retried answer
                        Some("reset") => viewer.text.clear(),
                        _ => {}
                    }
                }
            }
            ServeFrame::Result(r) => {
                let id = r.id.unwrap_or(0);
                let ok = r.ok;
                let prompt_accepted = ok
                    && r.data["blocked"] != json!(true)
                    && !matches!(
                        r.data["stopReason"].as_str(),
                        Some("aborted" | "content_filter" | "error" | "omit_images")
                    );
                if id == self.prompt_id {
                    self.busy = false;
                    self.turn_finished();
                    self.turn_started = None;
                    self.turn_chars = 0;
                    self.last_kind = None;
                    self.last_retry = None;
                    self.current_prompt = None; // the pin retires with the turn
                    // a prompt's claimed background results are handled only if that turn
                    // succeeded; otherwise keep them for another offer instead of dropping them
                    let ridden = std::mem::take(&mut self.background_ride_uids);
                    if !prompt_accepted && !ridden.is_empty() {
                        self.background_reconcile_pending.extend(ridden);
                        self.background_retry_attempts =
                            self.background_retry_attempts.saturating_add(1);
                        if self.background_retry_attempts >= 3 {
                            self.background_wait_prompt = true;
                            self.background_retry = None;
                        } else {
                            let delay =
                                Self::background_retry_delay(self.background_retry_attempts);
                            self.background_retry = Some(std::time::Instant::now() + delay);
                        }
                    }
                    // kept slash commands, then the local queue: the next ask goes out now
                    self.turn_over(serve);
                    // auto recap: the answer's whole first line, so a glance reconstructs
                    // what this long turn actually produced. Never cut: the chat wraps it,
                    // and a cut mid-sentence ("…同事如果现在就看这份文档，可") reads as a bug.
                    // A /flow review that did not fix anything has no new answer; repeating
                    // the previous turn's line would look like this review wrote it.
                    let recap = r.data["flowReview"]
                        .as_str()
                        .map(|s| s == "fixed")
                        .unwrap_or(true);
                    if recap {
                        // only THIS turn's text counts: a final reply with no answer text
                        // (only reasoning, or nothing) must not borrow the previous reply's
                        // first line as if this turn had produced it
                        let fresh = self.reply_seq > self.turn_reply_mark;
                        let head = if fresh {
                            self.assistant_replies.last().and_then(|last| {
                                let first =
                                    last.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                                let head = first.trim();
                                (!head.is_empty()).then(|| head.to_string())
                            })
                        } else {
                            None
                        };
                        match head {
                            Some(head) => self.push(
                                tr!("✓ 本轮：{head}" | "✓ This turn: {head}"),
                                Tone::Muted,
                            ),
                            None => self.push(
                                tr!("（本轮没有正文）" | "(no answer text this turn)"),
                                Tone::Muted,
                            ),
                        }
                    }
                    for line in &mut self.lines {
                        if line.prompt_state == Some(PromptState::Running) {
                            line.prompt_state = Some(PromptState::Completed);
                        }
                    }
                    // turn done and nothing queued: an un-handled suggestion takes
                    // the panel with 接受/忽略
                    if !self.busy {
                        self.arm_pending_panel();
                        // an interrupted or failed turn judges nothing: a commit it never
                        // finished must not retire the label
                        if !ok {
                            self.commit_turn_sig = None;
                        }
                        // the turn may have changed git: refresh the rule's labels
                        self.refresh_git_state(serve);
                    }
                    self.refresh_popup();
                    // a content-policy refusal: serve dropped the prompt from the context and
                    // sent it back — preload it for rephrasing (never over typed text)
                    if r.data["blocked"].as_bool() == Some(true) {
                        let text = r.data["text"].as_str().unwrap_or("").to_string();
                        if !text.is_empty() && self.input.is_empty() {
                            self.input = text.chars().collect();
                            self.cursor = self.input.len();
                            self.push(
                                t("✎ 原句已放回输入框：改写后重发，或 /model 换一个模型", "✎ The original is back in the input box: rephrase and resend, or switch with /model"),
                                Tone::Muted,
                            );
                        }
                    }
                    if !ok {
                        // the same failure usually arrived a moment ago as an `error` frame
                        let msg = format!("error: {}", r.error.as_deref().unwrap_or("?"));
                        if self.lines.last().map(|l| l.text.as_str()) != Some(msg.as_str()) {
                            // the refusal's own explanation already says what happened
                            let blocked = r.data["blocked"].as_bool() == Some(true);
                            if !blocked {
                                self.push(msg, Tone::Error);
                            } else {
                                self.push(
                                    r.error.as_deref().unwrap_or("?").to_string(),
                                    Tone::Error,
                                );
                            }
                        }
                    }
                    self.maybe_reconcile_background(serve);
                    return;
                }
                if let Some(pos) = self.pending.iter().position(|(pid, _)| *pid == id) {
                    let kind = self.pending.remove(pos).1;
                    let d = &r.data;
                    if ok {
                        self.context_tokens =
                            d["contextTokens"].as_u64().unwrap_or(self.context_tokens);
                        self.context_window =
                            d["contextWindow"].as_u64().unwrap_or(self.context_window);
                    }
                    match (kind, ok) {
                        (Pending::ArgModels, ok) => {
                            if ok {
                                self.arg_models = Self::model_ids(d);
                                self.arg_groups = Self::string_array(&d["groups"]);
                                self.arg_groups_missing = Self::string_array(&d["groupsMissing"]);
                                // the list arrived while "/model …" is still being typed
                                self.refresh_popup();
                            }
                        }
                        (Pending::ArgWorktrees, ok) => {
                            // a quiet fetch: the names fill in, then the menu if still due
                            self.arg_worktrees.clear();
                            if ok && let Some(list) = d["worktrees"].as_array() {
                                for w in list {
                                    if let Some(name) = w["name"].as_str() {
                                        self.arg_worktrees.push((
                                            name.to_string(),
                                            w["branch"].as_str().unwrap_or("").to_string(),
                                            w["dirty"].as_i64().unwrap_or(-1),
                                        ));
                                    }
                                }
                            }
                            self.arg_worktrees_fetched = true;
                            if self.popup.is_none() && !self.picker.is_some() {
                                self.worktree_popup(serve);
                            }
                        }
                        (Pending::ArgSessions, ok) => {
                            if ok {
                                self.remember_session_aliases(d);
                                self.arg_sessions = d["sessions"]
                                    .as_array()
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(|s| {
                                                let id = s["id"].as_str()?.to_string();
                                                let name = s["name"].as_str().unwrap_or("");
                                                let topic = s["topic"].as_str().unwrap_or("");
                                                let what = if name.is_empty() {
                                                    topic.to_string()
                                                } else {
                                                    name.to_string()
                                                };
                                                let what = match s["alias"]
                                                    .as_str()
                                                    .filter(|a| !a.is_empty())
                                                {
                                                    Some(a) if what.is_empty() => a.to_string(),
                                                    Some(a) => format!("{a} · {what}"),
                                                    None => what,
                                                };
                                                let what = match s["alias"]
                                                    .as_str()
                                                    .filter(|a| !a.is_empty())
                                                {
                                                    // an alias leads: it is what the user typed to get here
                                                    Some(a) if what.is_empty() => a.to_string(),
                                                    Some(a) => format!("{a} · {what}"),
                                                    None => what.to_string(),
                                                };
                                                let label = format!(
                                                    "{} · {}",
                                                    s["ago"].as_str().unwrap_or(""),
                                                    what.chars().take(40).collect::<String>()
                                                );
                                                Some((
                                                    id,
                                                    label,
                                                    s["current"].as_bool().unwrap_or(false),
                                                ))
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                // fresh list while "/send " is still being typed: show it
                                self.refresh_popup();
                            }
                        }
                        (Pending::Models, true) => {
                            let cur = d["current"].as_str().unwrap_or("").to_string();
                            self.arg_groups = Self::string_array(&d["groups"]);
                            self.arg_groups_missing = Self::string_array(&d["groupsMissing"]);
                            let missing =
                                |name: &str| self.arg_groups_missing.iter().any(|m| m == name);
                            let mut items: Vec<PickItem> = self
                                .arg_groups
                                .iter()
                                .map(|name| PickItem {
                                    group: t("模型组", "groups").into(),
                                    id: name.clone(),
                                    label: name.clone(),
                                    note: if missing(name) {
                                        t(
                                            "尚未配置 · 选它会说明怎么配",
                                            "not set up · choosing it says how",
                                        )
                                        .into()
                                    } else {
                                        t("按顺序切换", "in order").into()
                                    },
                                    warn: missing(name),
                                    current: self.model_group.as_deref() == Some(name.as_str()),
                                })
                                .collect();
                            if let Some(list) = d["models"].as_array() {
                                items.extend(list.iter().filter_map(|m| {
                                    let id = m["id"].as_str()?.to_string();
                                    let cw = m["contextWindow"].as_u64().unwrap_or(0);
                                    Some(PickItem {
                                        warn: !m["keyed"].as_bool().unwrap_or(false),
                                        note: if cw == 0 {
                                            String::new()
                                        } else {
                                            format!("{}k", cw / 1000)
                                        },
                                        current: id == cur,
                                        label: id.clone(),
                                        group: m["platform"].as_str().unwrap_or("").to_string(),
                                        id,
                                    })
                                }));
                            }
                            // a source without a key says so instead of showing an empty group
                            if let Some(gs) = d["gateways"].as_array() {
                                for g in gs {
                                    if g["hasKey"].as_bool().unwrap_or(false) {
                                        continue;
                                    }
                                    let env = g["keyEnv"].as_str().unwrap_or("?");
                                    let label = g["label"].as_str().unwrap_or("?");
                                    items.push(PickItem {
                                        group: label.to_string(),
                                        id: String::new(),
                                        label: tr!("需设置 {env}" | "set {env} to list this source"),
                                        note: tr!("{label} · 设置后重开 /model 动态列出" | "{label} · reopen /model once set"),
                                        warn: true,
                                        current: false,
                                    });
                                }
                            }
                            // grok's model picker: each model shows its reasoning level, ←→ changes
                            // it for the highlighted row, Enter switches to both
                            self.arg_models = Self::model_ids(d);
                            let mut picker = Picker::new(PickerKind::Model, items);
                            picker.efforts = d["models"]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|m| {
                                            Some((
                                                m["id"].as_str()?.to_string(),
                                                Self::string_array(&m["efforts"]),
                                            ))
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            // what was chosen before: the level in use now, and the ones kept for other models
                            picker.effort_pick = self.effort_memory.clone();
                            if self.effort != "off" {
                                picker
                                    .effort_pick
                                    .insert(self.model.clone(), self.effort.clone());
                            }
                            self.picker = Some(picker);
                        }
                        (Pending::Sessions, true) => {
                            self.remember_session_aliases(d);
                            // a refresh keeps the picker's filters and selection
                            let prev = self.picker.take().filter(|p| Picker::session_scoped(p.kind));
                            let items = session_pick_items(d);
                            if items.is_empty() {
                                self.push(t("还没有会话", "no sessions yet"), Tone::Muted);
                            } else {
                                let kind = self
                                    .session_pick
                                    .take()
                                    .or(prev.as_ref().map(|p| p.kind))
                                    .unwrap_or(PickerKind::Session);
                                // the current session is never a handoff/takeover partner
                                let items: Vec<PickItem> = if kind == PickerKind::Session {
                                    items
                                } else {
                                    items.into_iter().filter(|i| !i.current).collect()
                                };
                                if items.is_empty() {
                                    self.push(
                                        t(
                                            "没有其他正在运行的会话 · /resume 可看历史会话",
                                            "no other live session · /resume lists history",
                                        ),
                                        Tone::Muted,
                                    );
                                } else {
                                    let mut picker = Picker::new(kind, items);
                                    picker.cwd = self
                                        .serve_cwd
                                        .as_ref()
                                        .map(|p| p.display().to_string())
                                        .unwrap_or_default();
                                    picker.branch = self.serve_branch.clone();
                                    picker.scopes = d["sessions"]
                                        .as_array()
                                        .map(|a| {
                                            a.iter()
                                                .filter_map(|s| {
                                                    Some((
                                                        s["id"].as_str()?.to_string(),
                                                        s["cwd"].as_str().unwrap_or("").to_string(),
                                                        s["branch"]
                                                            .as_str()
                                                            .unwrap_or("")
                                                            .to_string(),
                                                    ))
                                                })
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    picker.session_rows = session_rows_from(d);
                                    picker.session_total = d["total"]
                                        .as_u64()
                                        .unwrap_or(picker.items.len() as u64)
                                        as usize;
                                    if let Some(prev) = prev {
                                        picker.query = prev.query;
                                        picker.session_idle = prev.session_idle;
                                        picker.session_state = prev.session_state;
                                        picker.session_sort = prev.session_sort;
                                        picker.all_projects = prev.all_projects;
                                        picker.branch_only = prev.branch_only;
                                        picker.bulk_armed = prev.bulk_armed;
                                        picker.purge_armed = prev.purge_armed;
                                        picker.sel = prev.sel.min(picker.items.len().saturating_sub(1));
                                    }
                                    self.picker = Some(picker);
                                }
                            }
                        }
                        (Pending::SessionsMore, true) => {
                            self.remember_session_aliases(d);
                            // the next page: append, keep the selection where it was
                            let more = session_pick_items(d);
                            let total = d["total"].as_u64().unwrap_or(0) as usize;
                            let rows = session_rows_from(d);
                            if let Some(p) = self.picker.as_mut() {
                                p.items.extend(more);
                                p.session_rows.extend(rows);
                                p.session_total = total;
                                p.scopes.extend(
                                    d["sessions"]
                                        .as_array()
                                        .map(|a| {
                                            a.iter()
                                                .filter_map(|s| {
                                                    Some((
                                                        s["id"].as_str()?.to_string(),
                                                        s["cwd"].as_str().unwrap_or("").to_string(),
                                                        s["branch"]
                                                            .as_str()
                                                            .unwrap_or("")
                                                            .to_string(),
                                                    ))
                                                })
                                                .collect::<Vec<_>>()
                                        })
                                        .unwrap_or_default(),
                                );
                            }
                        }
                        (Pending::SessionDetail, true) => {
                            if let Some(det) = d["session"].as_object() {
                                let text = session_detail_text(&Value::Object(det.clone()));
                                let title = tr!(
                                    "会话详情 · {}" | "Session detail · {}",
                                    short_session(det.get("id").and_then(|v| v.as_str()).unwrap_or(""))
                                );
                                let v = crate::viewer::Viewer::read_only(title, text);
                                // the built-in viewer, always (see the preview comment)
                                self.viewer = Some(v);
                            }
                        }
                        (Pending::SessionOp, true) => {
                            let action = d["action"].as_str().unwrap_or("");
                            let dry = d["dryRun"].as_bool() == Some(true);
                            if d["op"] == "trash" && d.get("dryRun").is_none() && d.get("moved").is_some() {
                                self.push(
                                    tr!(
                                        "🗑 已移入回收站 {} 个 · ctrl+z 撤销" | "🗑 Moved {} to the recycle bin · ctrl+z undoes it",
                                        d["moved"].as_u64().unwrap_or(0)
                                    ),
                                    Tone::Success,
                                );
                            } else if d.get("dryRun").is_some() {
                                // the bulk plan: show the numbers, arm the confirm
                                let kept = d["selected"].as_u64().unwrap_or(0);
                                let bytes = d["bytes"].as_u64().unwrap_or(0) as f64 / 1e6;
                                let ex = d["excluded"]
                                    .as_array()
                                    .map(|a| {
                                        a.iter()
                                            .map(|e| {
                                                format!(
                                                    "{} {}",
                                                    match e["reason"].as_str().unwrap_or("") {
                                                        "current" => t("当前会话", "current"),
                                                        "live" => t("运行中", "live"),
                                                        "pinned" => t("置顶", "pinned"),
                                                        "goal" => t("有 goal", "has goal"),
                                                        "latest" => t("每项目最新", "latest per project"),
                                                        other => other,
                                                    },
                                                    e["count"].as_u64().unwrap_or(0)
                                                )
                                            })
                                            .collect::<Vec<_>>()
                                            .join(" · ")
                                    })
                                    .unwrap_or_default();
                                if dry {
                                    if let Some(p) = self.picker.as_mut() {
                                        p.bulk_armed = kept > 0;
                                    }
                                    self.push(
                                        tr!(
                                            "批量{}：{} 个（{:.1} MB），排除 {} · 再按 ctrl+g 确认" | "Bulk {}: {} session(s) ({:.1} MB), excluded {} · press ctrl+g again to confirm",
                                            match action {
                                                "purge" => t("永久删除", "delete"),
                                                "archive" => t("归档", "archive"),
                                                _ => t("移入回收站", "move to recycle bin"),
                                            },
                                            kept,
                                            bytes,
                                            if ex.is_empty() { t("无", "none").to_string() } else { ex }
                                        ),
                                        if kept > 0 { Tone::Warning } else { Tone::Muted },
                                    );
                                }
                            } else if d.get("tags").is_some() {
                                let tags: Vec<&str> = d["tags"]
                                    .as_array()
                                    .map(|a| a.iter().filter_map(|t| t.as_str()).collect())
                                    .unwrap_or_default();
                                self.push(
                                    if tags.is_empty() {
                                        t("🏷 标签已清空", "🏷 Tags cleared").to_string()
                                    } else {
                                        tr!(
                                            "🏷 标签已更新：{}" | "🏷 Tags updated: {}",
                                            tags.join(" ")
                                        )
                                    },
                                    Tone::Success,
                                );
                            } else if let Some(v) = d.get("restored").and_then(|v| v.as_u64()) {
                                self.push(
                                    tr!("↩ 已恢复 {} 个会话" | "↩ Restored {} session(s)", v),
                                    Tone::Success,
                                );
                            } else if let Some(v) = d.get("purged").and_then(|v| v.as_u64()) {
                                self.push(
                                    tr!(
                                        "🗑 已永久删除 {} 个会话（{:.1} MB）" | "🗑 Permanently deleted {} session(s) ({:.1} MB)",
                                        v,
                                        d["bytes"].as_u64().unwrap_or(0) as f64 / 1e6
                                    ),
                                    Tone::Success,
                                );
                            } else if let Some(v) = d.get("archived").and_then(|v| v.as_u64()) {
                                self.push(
                                    tr!("▣ 已归档 {} 个会话" | "▣ Archived {} session(s)", v),
                                    Tone::Success,
                                );
                            } else if d.get("trashed").is_some() {
                                self.push(
                                    tr!(
                                        "🗑 已移入回收站 {} 个 · ctrl+z 撤销" | "🗑 Moved {} to the recycle bin · ctrl+z undoes it",
                                        d["trashed"].as_u64().unwrap_or(0)
                                    ),
                                    Tone::Success,
                                );
                            }
                            // a bulk action consumed its confirm; any op refreshes the list
                            if let Some(p) = self.picker.as_mut() {
                                if d.get("dryRun").is_none() {
                                    p.bulk_armed = false;
                                }
                                p.purge_armed = None;
                            }
                            if d.get("dryRun").is_none() {
                                self.request_sessions(serve, 0, false);
                            }
                        }
                        (Pending::TimelineMenu, true) => {
                            // locate the clicked bubble's turn by its first line,
                            // then editlast (编辑重发) or rewind (回滚到这里) to that entry
                            let action = self.prompt_timeline_action;
                            let head = self.edit_target_head.clone().unwrap_or_default();
                            let hhead: String = head.trim().chars().take(8).collect();
                            let hit = d["nodes"].as_array().and_then(|nodes| {
                                nodes.iter().find_map(|n| {
                                    let f = n["firstLine"].as_str()?.trim();
                                    // match in either direction over the shorter
                                    // prefix: serve truncates at 80, we hold 40
                                    let n8: String = f.chars().take(8).collect();
                                    let matched = (n8.len() <= hhead.len()
                                        && hhead.starts_with(&n8))
                                        || (hhead.len() <= n8.len() && n8.starts_with(&hhead));
                                    matched.then(|| n["entryIndex"].as_u64().unwrap_or(0))
                                })
                            });
                            match hit {
                                Some(entry) if action == PromptTimelineAction::CutContext => {
                                    let id = serve.command(
                                        "cut_context",
                                        vec![("entryIndex", Value::from(entry))],
                                    );
                                    self.pending.push((id, Pending::CutContext));
                                    self.push(t("✂ 截断之前上下文中 …", "✂ Cutting earlier context …"), Tone::Muted);
                                }
                                Some(entry) if action == PromptTimelineAction::Rewind => {
                                    let id = serve.command(
                                        "rewind",
                                        vec![("entryIndex", Value::from(entry))],
                                    );
                                    self.pending.push((id, Pending::Rewind));
                                    self.push(t("⟲ 回滚中 …", "⟲ Rewinding …"), Tone::Muted);
                                }
                                Some(entry) => {
                                    let id = serve.command(
                                        "editlast",
                                        vec![("entryIndex", Value::from(entry))],
                                    );
                                    self.pending.push((id, Pending::EditLast));
                                }
                                None => {
                                    self.push(
                                        t("没在时间轴上找到这条消息（可能已被回滚）", "That message is not on the timeline (it may have been rewound past)"),
                                        Tone::Error,
                                    );
                                }
                            }
                            self.prompt_timeline_action = PromptTimelineAction::Edit;
                        }
                        (Pending::CutContext, true) => {
                            let dropped = d["droppedCount"].as_u64().unwrap_or(0);
                            let messages = d["contextMessages"].as_u64().unwrap_or(0);
                            self.push(
                                tr!(
                                    "✂ 已截断之前上下文 · 模型从这里继续读 · 聊天记录完整保留 · 丢弃 {dropped} 条 / 当前 {messages} 条" |
                                    "✂ Earlier context cut · the model starts here · chat stays intact · dropped {dropped} / now {messages} messages"
                                ),
                                Tone::Success,
                            );
                        }
                        (Pending::CutContext, false) => {}
                        (Pending::EditLast, true) => {
                            if let Some(prompt) = d["prompt"].as_str() {
                                self.input = prompt.chars().collect();
                                self.cursor = self.input.len();
                                self.push(
                                    t("✎ 原句已载入输入框，修改后回车重发（该回合已回滚）", "✎ Your original prompt is back in the input box; edit it and press Enter to resend (that turn was rewound)"),
                                    Tone::Success,
                                );
                            } else {
                                self.push(
                                    t(
                                        "editlast: 没有可编辑的回合",
                                        "editlast: there is no turn to edit",
                                    ),
                                    Tone::Muted,
                                );
                            }
                        }
                        (Pending::ResumeResolve, true) => {
                            if let Some(full) = d["id"].as_str() {
                                // the busy gate ran when the resolve was sent, but the
                                // reply lands later: a turn started in between must not
                                // be torn down by switch_session (it wipes the stream,
                                // pending replies and serve child). Re-check at the
                                // reply boundary — busy now drops the resolve entirely,
                                // leaving the nav history and the turn alone.
                                if self.busy {
                                    self.push(
                                        t(
                                            "回合进行中，已取消切换会话",
                                            "A turn is running; the session switch was cancelled",
                                        ),
                                        Tone::Muted,
                                    );
                                    return;
                                }
                                self.push(
                                    tr!("↻ 恢复会话 {full} …" | "↻ resuming session {full} …"),
                                    Tone::Muted,
                                );
                                self.switch_session(Some(full.to_string()));
                            }
                        }
                        (Pending::SessionPreview, true) => {
                            if let Some(preview) = d["preview"].as_str() {
                                let head: String = preview
                                    .lines()
                                    .next()
                                    .unwrap_or("")
                                    .chars()
                                    .take(40)
                                    .collect();
                                let v = crate::viewer::Viewer::read_only(
                                    tr!("会话预览 · {head}" | "Session preview · {head}"),
                                    preview.to_string(),
                                );
                                // the built-in viewer, always: a peek at a session is not
                                // worth an editor launch (nobody wants nvim for this)
                                self.viewer = Some(v);
                            }
                        }
                        (Pending::Model, false) => {
                            // a group `config.json` does not define: serve sent the
                            // explanation. It belongs to what was just typed, so it opens
                            // under the input box instead of joining the transcript
                            let help = d["help"].as_str().unwrap_or("").to_string();
                            if help.is_empty() {
                                self.push(
                                    format!("error: {}", r.error.as_deref().unwrap_or("?")),
                                    Tone::Error,
                                );
                            } else {
                                self.input_note = Some(InputNote {
                                    text: help,
                                    ..Default::default()
                                });
                            }
                        }
                        (Pending::Model, true) => {
                            self.input_note = None;
                            self.display_model(d["model"].as_str().unwrap_or("?").into());
                            self.model_home = d["modelHome"]
                                .as_str()
                                .unwrap_or(self.model.as_str())
                                .to_string();
                            self.model_group = d["modelGroup"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .map(str::to_string);
                            self.model_flash_until = None;
                            self.effort = d["effort"].as_str().unwrap_or("off").into();
                            self.remember_effort();
                            self.efforts = Self::string_array(&d["efforts"]);
                            let saved = d["saved"].as_bool().unwrap_or(true);
                            self.push(
                                if saved {
                                    tr!(
                                        "模型 → {}（已存为默认）" | "model → {} (saved as default)",
                                        self.model
                                    )
                                } else {
                                    tr!(
                                        "模型 → {}（仅本会话）" | "model → {} (this session only)",
                                        self.model
                                    )
                                },
                                Tone::Muted,
                            );
                            if let Some(w) = d["warning"].as_str() {
                                self.push(format!("! {w}"), Tone::Warning);
                            }
                            // the level chosen for the previous model does not exist on this one
                            if let Some(old) = d["effortDropped"].as_str() {
                                let choices = self.efforts.join(" · ");
                                self.push(
                                    if self.efforts.is_empty() {
                                        tr!("推理力度 {old} 对 {} 不适用，已关闭 · 这个模型没有可选档位" | "Reasoning effort {old} does not apply to {} and was turned off · this model has no levels to choose", self.model)
                                    } else {
                                        tr!("推理力度 {old} 对 {} 不适用，已关闭 · 可选 {choices} · off" | "Reasoning effort {old} does not apply to {} and was turned off · choose from {choices} · off", self.model)
                                    },
                                    Tone::Warning,
                                );
                            }
                        }
                        (Pending::Mode, true) => {
                            self.mode = d["mode"].as_str().unwrap_or("?").into();
                            self.push(tr!("模式 → {}" | "mode → {}", self.mode), Tone::Muted);
                        }
                        (Pending::Budget, true) => {
                            // the serve's lines and this session's spend, both in CNY
                            let g = |k: &str| d[k].as_f64().unwrap_or(0.0);
                            if g("pauseCny") <= 0.0 {
                                self.push(
                                    tr!(
                                        "费用闸门：已关闭 · 本会话 {}"
                                            | "cost gate: off · this session {}",
                                        format!("¥{:.2}", g("spentCny"))
                                    ),
                                    Tone::Muted,
                                );
                            } else {
                                self.push(
                                    tr!(
                                        "费用闸门：提醒 ¥{:.2} · 暂停 ¥{:.2} · 单次提醒 ¥{:.2} · 本会话已花 ¥{:.2}{}" |
                                        "cost gate: warn ¥{:.2} · pause ¥{:.2} · per-call ¥{:.2} · this session ¥{:.2}{}",
                                        g("warnCny"), g("pauseCny"), g("perCallCny"), g("spentCny"),
                                        if d["hard"].as_bool().unwrap_or(false) { tr!(" · 无交互也暂停" | " · pauses headless too") } else { String::new() }
                                    ),
                                    Tone::Muted,
                                );
                            }
                        }
                        (Pending::Budget, false) => {}
                        (Pending::Cache, true) => {
                            // the curve and the verdict, each non-empty line its own chat line
                            for line in d["report"].as_str().unwrap_or("").lines() {
                                if !line.trim().is_empty() {
                                    self.push(line.to_string(), Tone::Muted);
                                }
                            }
                        }
                        (Pending::Cache, false) => {}
                        (Pending::Compact, true) => self.push(
                            tr!(
                                "压缩：{} · 上下文 {} 条消息" | "compact: {} · context {} messages",
                                d["compacted"].as_bool().unwrap_or(false),
                                d["contextMessages"].as_u64().unwrap_or(0)
                            ),
                            Tone::Muted,
                        ),
                        (Pending::Status, true) => {
                            // badges follow the serve truth (goal cleared by /goal off, done, set externally …)
                            self.goal_text = d["goal"].as_str().map(|g| g.to_string());
                            self.plan_mode = d["plan"].as_bool().unwrap_or(self.plan_mode);
                            if let Some(m) = d["mode"].as_str() {
                                self.mode = m.into();
                            }
                            let t = &d["sessionTokens"];
                            let (tin, tout, tcache) = (
                                t["input"].as_u64().unwrap_or(0),
                                t["output"].as_u64().unwrap_or(0),
                                t["cacheRead"].as_u64().unwrap_or(0),
                            );
                            let cache_note = if tin + tcache > 0 {
                                tr!(
                                    " · 缓存命中 {}%" | " · cache hit {}%",
                                    tcache * 100 / (tin + tcache)
                                )
                            } else {
                                String::new()
                            };
                            // The cost in CNY first (the currency the bill is paid in), USD beside
                            // it (the accounting unit), or 未定价/unpriced when the model has no
                            // price table — never a confident $0.0000 for a price we do not know.
                            let usd = d["totalCostUsd"].as_f64().unwrap_or(0.0);
                            let priced = d["costPriced"].as_bool().unwrap_or(true);
                            let rate = d["cnyRate"].as_f64().filter(|r| *r > 0.0).unwrap_or(6.66);
                            let money = if !priced {
                                tr!("未定价" | "unpriced")
                            } else {
                                let cny = d["totalCostCny"].as_f64().unwrap_or(usd * rate);
                                format!("¥{cny:.2} (${usd:.4})")
                            };
                            // the main/sub split, when a sub-agent actually spent something
                            let sub = d["subAgentCostUsd"].as_f64().unwrap_or(0.0);
                            let split = if sub > 0.0 && priced {
                                let sub_cny = d["subAgentCostCny"].as_f64().unwrap_or(sub * rate);
                                tr!(" · 子代理 ¥{:.2}" | " · sub-agents ¥{:.2}", sub_cny)
                            } else {
                                String::new()
                            };
                            self.push(
                                tr!(
                                    "session {} · {} · {} · {} msgs · {} · tokens 入{} 出{}{cache_note}{split} · {}" | "session {} · {} · {} · {} msgs · {} · tokens in {} out {}{cache_note}{split} · {}",
                                    d["sessionId"].as_str().unwrap_or("?"),
                                    d["model"].as_str().unwrap_or("?"),
                                    d["mode"].as_str().unwrap_or("?"),
                                    d["contextMessages"].as_u64().unwrap_or(0),
                                    money,
                                    tin,
                                    tout,
                                    d["cwd"].as_str().unwrap_or("?"),
                                ),
                                Tone::Muted,
                            );
                            if let Some(line) = d["configSources"].as_str() {
                                self.push(line, Tone::Muted);
                            }
                        }
                        (Pending::Skill, true) => {
                            if let Some(f) = d["draft"].as_str() {
                                self.push(tr!("草稿 → {f}" | "draft → {f}"), Tone::Muted);
                                self.push(
                                    t(
                                        "编辑它的描述和步骤，然后：/skill finish <file>",
                                        "edit its description + steps, then: /skill finish <file>",
                                    ),
                                    Tone::Muted,
                                );
                            } else if let Some(f) = d["skill"].as_str() {
                                self.push(tr!("技能 → {f}" | "skill → {f}"), Tone::Success);
                            } else if let Some(list) = d["drafts"].as_array() {
                                self.push(
                                    t(
                                        "用法：/skill finish <draft file>",
                                        "usage: /skill finish <draft file>",
                                    ),
                                    Tone::Muted,
                                );
                                for f in list.iter().filter_map(|x| x.as_str()) {
                                    self.push(format!("  {f}"), Tone::Muted);
                                }
                            }
                        }
                        (Pending::Diff, true) => {
                            let title = if d["isError"].as_bool().unwrap_or(false) {
                                t("diff 错误", "diff error")
                            } else if d["staged"].as_bool().unwrap_or(false) {
                                t("暂存 diff", "Staged diff")
                            } else {
                                t("工作区 diff", "Working-tree diff")
                            };
                            self.viewer = Some(Viewer::read_only(
                                title,
                                d["diff"]
                                    .as_str()
                                    .unwrap_or(t("干净 — 没有改动", "clean — nothing changed")),
                            ));
                        }
                        (Pending::Btw, true) => {
                            self.btw_id = None;
                            // a prompt queued behind the side question is still running
                            self.busy = self.turn_started.is_some();
                            let title = self.btw_title.take().unwrap_or_else(|| "临时提问".into());
                            let text = d["text"].as_str().unwrap_or("");
                            if !text.is_empty() {
                                if let Some(viewer) = self.viewer.as_mut()
                                    && viewer.title == title
                                {
                                    viewer.text = text.into();
                                } else {
                                    // the viewer was closed or replaced mid-flight; the
                                    // answer was paid for, so reopen it rather than drop it
                                    self.viewer = Some(Viewer::read_only(title, text));
                                }
                            }
                            // kept slash commands, then the next queued prompt
                            self.turn_over(serve);
                        }
                        (Pending::Timeline, true) => {
                            let mut items: Vec<PickItem> = d["nodes"]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .enumerate()
                                        .filter_map(|(i, n)| {
                                            let entry = n["entryIndex"].as_u64()?;
                                            let snap = n["hasSnapshot"].as_bool().unwrap_or(false);
                                            let first: String = n["firstLine"]
                                                .as_str()
                                                .unwrap_or("")
                                                .chars()
                                                .take(48)
                                                .collect();
                                            let ts =
                                                n["ts"].as_str().unwrap_or("").replace('T', " ");
                                            let ts: String = ts.chars().take(16).collect();
                                            Some(PickItem {
                                                group: String::new(),
                                                label: format!("#{i} · {ts} · {first}"),
                                                note: if snap {
                                                    t("✓ 代码快照", "✓ Code snapshot").into()
                                                } else {
                                                    t(
                                                        "无代码快照（仅对话）",
                                                        "No code snapshot (conversation only)",
                                                    )
                                                    .into()
                                                },
                                                warn: false,
                                                current: false,
                                                id: entry.to_string(),
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            // newest first with the cursor on it: a rewind usually goes back a
                            // step or two, and /resume lists newest first too. #i keeps the
                            // chronological index (#0 = oldest) so labels don't shift.
                            items.reverse();
                            self.picker = Some(Picker::new(PickerKind::Timeline, items));
                        }
                        (Pending::Rewind, true) | (Pending::Undo, true) | (Pending::Redo, true) => {
                            let restored = d["codeRestored"].as_bool().unwrap_or(false);
                            let what = match kind {
                                Pending::Undo => "undo",
                                Pending::Redo => "redo",
                                _ => "rewind",
                            };
                            let deleted_names: Vec<String> = d["deleted"]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|x| x.as_str().map(|f| f.to_string()))
                                        .take(3)
                                        .collect()
                                })
                                .unwrap_or_default();
                            let deleted = d["deleted"].as_array().map(|a| a.len()).unwrap_or(0);
                            let kept = d["kept"].as_array().map(|a| a.len()).unwrap_or(0);
                            let kept_names: Vec<String> = d["kept"]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|x| x.as_str().map(|f| f.to_string()))
                                        .take(3)
                                        .collect()
                                })
                                .unwrap_or_default();
                            let kept_note = if kept_names.is_empty() {
                                String::new()
                            } else {
                                format!("（{}）", kept_names.join(", "))
                            };
                            let names = if deleted_names.is_empty() {
                                String::new()
                            } else {
                                format!("（{}）", deleted_names.join(", "))
                            };
                            self.push(
                                tr!(
                                    "⟲ {what} 完成 · 代码{} · 删除遗留 {deleted} 个文件{names} · 保留用户文件 {kept} 个{kept_note}" | "⟲ {what} done · code {} · {deleted} leftover file(s) deleted{names} · {kept} of your file(s) kept{kept_note}",
                                    if restored { t("已恢复", "restored") } else { t("未变（无快照）", "unchanged (no snapshot)") }
                                ),
                                Tone::Muted,
                            );
                        }
                        (Pending::Fork, true) => {
                            if let Some(id) = d["sessionId"].as_str() {
                                self.push(
                                    tr!("⑂ 分叉 → {id} …" | "⑂ fork → {id} …"),
                                    Tone::Success,
                                );
                                self.switch_session(Some(id.to_string()));
                            }
                        }
                        (Pending::Send, true) => {
                            let to = short_session(d["to"].as_str().unwrap_or("?")).to_string();
                            let live = d["targetLive"]["pid"].as_u64().is_some();
                            self.push(
                                if live {
                                    tr!("✉ 消息已发给会话 {to}" | "✉ Message sent to session {to}")
                                } else {
                                    tr!("✉ 消息已排队给会话 {to}（未在运行 · 它下次打开时收到）" | "✉ Message queued for session {to} (it is not running · it gets it the next time it opens)")
                                },
                                Tone::Success,
                            );
                        }
                        (Pending::Handoff, true) => {
                            let target: String = d["target"]
                                .as_str()
                                .unwrap_or("?")
                                .chars()
                                .take(8)
                                .collect();
                            let q = d["queueId"].as_str().unwrap_or("?");
                            if d["full"].as_bool().unwrap_or(false) {
                                let n = d["chars"].as_u64().unwrap_or(0);
                                self.push(
                                    tr!("⇢ 完整对话记录（{n} 字符，不含工具输出）已发给会话 {target} · 当前会话照常继续" | "⇢ Full transcript ({n} chars, tool output left out) sent to session {target} · you keep working here"),
                                    Tone::Success,
                                );
                            } else {
                                self.push(
                                    tr!("⇢ 进展摘要已分享给会话 {target} · 它下次运行时并入上下文（7 天内）" | "⇢ Brief shared with session {target} · it joins that context the next time it runs (within 7 days)"),
                                    Tone::Success,
                                );
                            }
                            if let Some(pid) = d["targetLive"]["pid"].as_u64() {
                                self.push(
                                    tr!("  ⚠ 会话 {target} 正在另一个窗口打开（pid {pid}）· 那边空闲时约 2 秒内自动并入" | "  ⚠ Session {target} is open in another window (pid {pid}) · it joins automatically while that session is idle (within ~2s)"),
                                    Tone::Warning,
                                );
                            }
                            self.push(
                                tr!("  撤回：/share cancel {q} · 查看：/share list"
                                    | "  Withdraw: /share cancel {q} · list: /share list"),
                                Tone::Muted,
                            );
                        }
                        (Pending::Hygiene, true) => {
                            let items = d["items"].as_array().cloned().unwrap_or_default();
                            let days = d["days"].as_u64().unwrap_or(14);
                            let snoozed = d["snoozed"].as_bool().unwrap_or(false);
                            self.open_hygiene_picker(&items, days, snoozed);
                        }
                        (Pending::StoragePlan, true) => {
                            self.open_storage_picker(d);
                        }
                        (Pending::StorageDone, true) => {
                            let n = d["count"].as_u64().unwrap_or(0);
                            let bytes = d["bytes"].as_u64().unwrap_or(0) as f64 / 1e6;
                            self.push(
                                if n > 0 {
                                    tr!(
                                        "🧹 已清理 {n} 项，释放 {bytes:.1} MB" | "🧹 Cleaned {n} item(s), freed {bytes:.1} MB"
                                    )
                                } else {
                                    t("🧹 没有可清理的（可能刚被清理过）", "🧹 Nothing to clean (it may have just been cleaned)").to_string()
                                },
                                if n > 0 { Tone::Success } else { Tone::Muted },
                            );
                            let rid = serve.command("cleanup_plan", vec![]);
                            self.pending.push((rid, Pending::StoragePlan));
                        }
                        (Pending::HygieneAck, true) => {
                            // one short line per action, then the list refreshes in place
                            if let Some(on) = d["snoozed"].as_bool() {
                                self.push(
                                    if on {
                                        t(
                                            "🧹 已不再自动提醒 · /hygiene 仍可查看",
                                            "🧹 Reminders off · /hygiene still lists",
                                        )
                                    } else {
                                        t("🧹 自动提醒已重新开启", "🧹 Reminders back on")
                                    },
                                    Tone::Success,
                                );
                            }
                            if let Some(n) = d["closed"].as_u64().filter(|n| *n > 0) {
                                self.push(
                                    tr!("🧹 已关闭 {n} 项闲置技能/MCP"
                                        | "🧹 Closed {n} idle skill(s)/MCP"),
                                    Tone::Success,
                                );
                            }
                            if let Some(n) = d["opened"].as_u64().filter(|n| *n > 0) {
                                self.push(
                                    tr!("🧹 已重开 {n} 项技能/MCP"
                                        | "🧹 Reopened {n} skill(s)/MCP"),
                                    Tone::Success,
                                );
                            }
                            if let Some(name) = d["name"].as_str() {
                                self.push(
                                    if d["enabled"].as_bool().unwrap_or(true) {
                                        tr!("🧹 已重开 {name}" | "🧹 Reopened {name}")
                                    } else {
                                        tr!("🧹 已关闭 {name}" | "🧹 Closed {name}")
                                    },
                                    Tone::Success,
                                );
                            }
                            if d["restart"].as_bool().unwrap_or(false) {
                                self.push(
                                    t(
                                        "  MCP 的关闭/重开在 /restart 后生效",
                                        "  MCP close/reopen takes effect after /restart",
                                    ),
                                    Tone::Muted,
                                );
                            }
                            let id = serve.command("hygiene", vec![]);
                            self.pending.push((id, Pending::Hygiene));
                        }
                        (Pending::BubbleFill, true) => {
                            self.bubble_fill = d["fill"].as_bool().unwrap_or(false);
                            self.push(
                                if self.bubble_fill {
                                    t(
                                        "用户气泡：圆角边框 + 底色",
                                        "User bubble: rounded border + tinted background",
                                    )
                                } else {
                                    t(
                                        "用户气泡：只留圆角边框，无底色",
                                        "User bubble: rounded border only, no background",
                                    )
                                },
                                Tone::Success,
                            );
                        }
                        (Pending::Discuss, true) => {
                            self.discuss_on = d["on"].as_bool().unwrap_or(false);
                            let back = d["mode"].as_str().unwrap_or("");
                            // serve moved the session read-only (or back): the chip follows
                            if let Some(m) = d["mode"].as_str().filter(|m| !m.is_empty()) {
                                self.mode = m.to_string();
                            }
                            // and the model label shows what the turns actually run on, which
                            // while a discussion borrows one is the borrowed model
                            if let Some(m) = d["model"].as_str().filter(|m| !m.is_empty()) {
                                self.display_model(m.to_string());
                            }
                            if let Some(effort) = d["effort"].as_str() {
                                self.effort = effort.to_string();
                                self.remember_effort();
                            }
                            if let Some(efforts) = d["efforts"].as_array() {
                                self.efforts = efforts
                                    .iter()
                                    .filter_map(|e| e.as_str().map(String::from))
                                    .collect();
                            }
                            let borrowed = d["model"].as_str().unwrap_or("");
                            let returns = d["modelBefore"]
                                .as_str()
                                .or(d["modelBack"].as_str())
                                .unwrap_or("");
                            let topic = self
                                .discuss_draft
                                .take()
                                .and_then(|_| d["topic"].as_str().map(|t| t.to_string()));
                            self.push(
                                if self.discuss_on {
                                    if borrowed.is_empty() || borrowed == returns {
                                        tr!("讨论模式开：只读，先谈理解；你确认后我才执行。选「理解正确，请执行」即开始" | "Discussion on: read-only, we talk it through first. Pick \"Understood — go ahead\" and I start")
                                    } else {
                                        tr!("讨论模式开：只读，这几轮用 {borrowed} 谈；你确认后回到 {returns} 再执行" | "Discussion on: read-only, these turns talk with {borrowed}; once you confirm it goes back to {returns} and I act")
                                    }
                                } else if returns.is_empty() || borrowed == returns {
                                    tr!("讨论结束，权限回到 {back}" | "discussion over, permission back to {back}")
                                } else {
                                    tr!("讨论结束，模型回到 {returns} · 权限回到 {back}" | "discussion over, model back to {returns} · permission back to {back}")
                                },
                                Tone::Success,
                            );
                            // accepted: the topic (selector removed) is what gets discussed
                            if let Some(t) = topic.filter(|t| !t.is_empty()) {
                                self.commit_prompt(serve, &t, None);
                            }
                        }
                        (Pending::Flow, true) => {
                            let on = d["on"].as_bool().unwrap_or(false);
                            self.flow_on = on;
                            self.flow_auto = d["level"] == "auto";
                            self.flow_model = d["level"] == "auto-model";
                            self.push(
                                if self.flow_model {
                                    t("flow 按难度自动：按需规划，选择本轮模型（fast / smart / 保持）和推理力度。", "flow auto model: plan as needed, choose fast, smart or keep, and tune effort for this prompt.")
                                } else if self.flow_auto {
                                    t("flow 按难度自动：按需规划，只调整本轮推理力度，不切换执行模型。", "flow auto effort: plan as needed and adjust effort for this round only, without switching execution models.")
                                } else if on {
                                    t("flow 开：需要时先用 plan 角色写计划。复查要另打 /flow review", "flow on: plan with the plan role when needed. Review is a separate /flow review")
                                } else {
                                    t("flow 关", "flow off")
                                },
                                Tone::Success,
                            );
                        }
                        (Pending::Autorun, true) => {
                            let pol = d["policy"].as_str().unwrap_or("?");
                            let n = d["runsLastHour"].as_u64().unwrap_or(0);
                            let cap = d["perHour"].as_u64().unwrap_or(0);
                            let depth = d["maxDepth"].as_u64().unwrap_or(0);
                            self.push(
                                tr!("⚡ 自动开工授权：{pol} · 深度上限 {depth} · 本小时已自动开工 {n}/{cap}" | "⚡ Auto-run policy: {pol} · depth cap {depth} · auto-starts this hour {n}/{cap}"),
                                Tone::Selected,
                            );
                            self.push(
                                t("  /autorun auto|ask|off · 跨会话 /send --run、/share --run 请求对方自动开工并自动反馈", "  /autorun auto|ask|off · cross-session /send --run, /share --run ask the target to auto-start and auto-feedback"),
                                Tone::Muted,
                            );
                        }
                        (Pending::HandoffList, true) => {
                            let list = d["handoffs"].as_array().cloned().unwrap_or_default();
                            if list.is_empty() {
                                self.push(
                                    t(
                                        "没有排队中的摘要或记录",
                                        "No briefs or transcripts are waiting",
                                    ),
                                    Tone::Muted,
                                );
                            }
                            for h in &list {
                                let short = |k: &str| -> String {
                                    short_session(h[k].as_str().unwrap_or("?")).to_string()
                                };
                                let at: String = h["queuedAt"]
                                    .as_str()
                                    .unwrap_or("")
                                    .chars()
                                    .take(16)
                                    .collect();
                                let mut tag = String::new();
                                if h["via"] == "copy" {
                                    tag.push_str(t(" · 完整记录", " · full transcript"));
                                }
                                if h["expired"].as_bool().unwrap_or(false) {
                                    tag.push_str(t(
                                        " · 已过期（打开时丢弃）",
                                        " · expired (dropped when opened)",
                                    ));
                                }
                                self.push(
                                    format!(
                                        "  {}  {} ⇢ {}  {}{tag}",
                                        h["queueId"].as_str().unwrap_or("?"),
                                        short("from"),
                                        short("target"),
                                        at.replace('T', " ")
                                    ),
                                    Tone::Selected,
                                );
                                let first = h["preview"]
                                    .as_str()
                                    .unwrap_or("")
                                    .lines()
                                    .find(|l| !l.trim().is_empty() && !l.starts_with('#'))
                                    .unwrap_or("")
                                    .chars()
                                    .take(80)
                                    .collect::<String>();
                                if !first.is_empty() {
                                    self.push(format!("    {first}"), Tone::Muted);
                                }
                            }
                            if !list.is_empty() {
                                self.push(
                                    t(
                                        "  撤回：/share cancel <queue id>",
                                        "  Withdraw: /share cancel <queue id>",
                                    ),
                                    Tone::Muted,
                                );
                            }
                        }
                        (Pending::HandoffCancel, true) => {
                            let target: String = d["target"]
                                .as_str()
                                .unwrap_or("?")
                                .chars()
                                .take(8)
                                .collect();
                            self.push(
                                tr!(
                                    "✕ 已撤回 {}（目标会话 {target}）"
                                        | "✕ Brief {} withdrawn (target session {target})",
                                    d["queueId"].as_str().unwrap_or("?")
                                ),
                                Tone::Success,
                            );
                        }
                        (Pending::Takeover, true) => {
                            let from: String =
                                short_session(d["from"].as_str().unwrap_or("?")).to_string();
                            self.push(
                                tr!("⇠ 已接管会话 {from} · 摘要："
                                    | "⇠ Took over session {from} · brief:"),
                                Tone::Success,
                            );
                            if let Some(pid) = d["sourceLive"]["pid"].as_u64() {
                                self.push(
                                    tr!("  ⚠ 会话 {from} 仍在另一个窗口打开（pid {pid}）· 摘要只是此刻的快照，那边的后续进展不会同步" | "  ⚠ Session {from} is still open in another window (pid {pid}) · the brief is a snapshot of now; what happens there afterwards is not synced"),
                                    Tone::Warning,
                                );
                            }
                            self.stream = d["brief"].as_str().unwrap_or("").to_string();
                            self.commit_stream();
                        }
                        (Pending::Branch, true) => {
                            self.push(
                                t("⑂ 已就地分叉 · 被放弃的未来保留在日志里，/redo 可找回", "⑂ Forked in place · the abandoned future stays in the log; /redo brings it back"),
                                Tone::Success,
                            );
                        }
                        (Pending::Tree, true) => {
                            let mut text = String::new();
                            if let Some(nodes) = d["nodes"].as_array() {
                                let ids: Vec<&str> = nodes
                                    .iter()
                                    .filter_map(|n| n["sessionId"].as_str())
                                    .collect();
                                for n in nodes {
                                    let id = n["sessionId"].as_str().unwrap_or("?");
                                    let name = n["name"].as_str().unwrap_or("");
                                    let fork_of = n["forkOf"]["sessionId"].as_str();
                                    let depth = fork_of
                                        .and_then(|p| ids.iter().position(|x| *x == p))
                                        .map(|p| p + 1)
                                        .unwrap_or(0);
                                    let indent: String = "  ".repeat(depth);
                                    let title = if name.is_empty() {
                                        id.to_string()
                                    } else {
                                        format!("{name} · {id}")
                                    };
                                    let current = if depth == 0 {
                                        t("（根）", "(root)")
                                    } else {
                                        ""
                                    };
                                    text.push_str(&format!("{indent}{title}{current}\n"));
                                }
                            }
                            self.viewer = Some(Viewer::read_only(
                                t("会话分叉树", "Session fork tree"),
                                text,
                            ));
                        }
                        (Pending::Find, true) => {
                            // the full id when serve handshook; `session` alone in old tests
                            let cur = if self.session_full.is_empty() {
                                self.session.clone()
                            } else {
                                self.session_full.clone()
                            };
                            let items: Vec<PickItem> = d["hits"]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|h| {
                                            let sid = h["sessionId"].as_str()?;
                                            let entry = h["entryIndex"].as_u64()?;
                                            let orphaned = h["orphaned"].as_bool().unwrap_or(false);
                                            let is_current = sid == cur;
                                            let first: String = h["firstLine"]
                                                .as_str()
                                                .unwrap_or("")
                                                .chars()
                                                .take(48)
                                                .collect();
                                            let snippet: String = h["snippet"]
                                                .as_str()
                                                .unwrap_or("")
                                                .chars()
                                                .take(60)
                                                .collect();
                                            let tag = if orphaned {
                                                t("⟲被放弃 ", "⟲abandoned ")
                                            } else {
                                                ""
                                            };
                                            let which = if is_current {
                                                t("本会话", "this session")
                                            } else {
                                                t("他会话", "other session")
                                            };
                                            Some(PickItem {
                                                group: String::new(),
                                                label: format!("[{which}] {tag}{first}"),
                                                note: snippet,
                                                warn: false,
                                                current: false,
                                                id: format!(
                                                    "{sid}:{entry}:{}",
                                                    if is_current { 1 } else { 0 }
                                                ),
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            if items.is_empty() {
                                self.push(t("find: 无命中", "find: no hits"), Tone::Muted);
                            } else {
                                self.picker = Some(Picker::new(PickerKind::Find, items));
                            }
                        }
                        (Pending::Export, true) => {
                            let path = d["path"].as_str().unwrap_or("?");
                            let format = d["format"].as_str().unwrap_or("md");
                            self.push(
                                tr!("已导出 {format} → {path}" | "Exported {format} → {path}"),
                                Tone::Success,
                            );
                        }
                        (Pending::Transcript, true) => {
                            let text = d["text"].as_str().unwrap_or("").to_string();
                            self.viewer = Some(Viewer::read_only(
                                t(
                                    "完整 transcript · ⟲=被放弃的未来",
                                    "Full transcript · ⟲ = an abandoned future",
                                ),
                                text,
                            ));
                        }
                        (Pending::Login, ok) => {
                            if !ok {
                                self.push(
                                    format!("登录：{}", r.error.as_deref().unwrap_or("failed")),
                                    Tone::Warning,
                                );
                            } else if d["loggedIn"] == Value::Bool(false) {
                                self.push(t("已退出登录", "Logged out"), Tone::Success);
                            } else {
                                self.push(
                                    tr!(
                                        "✓ 已登录 {}：{}" | "✓ Logged in to {}: {}",
                                        d["provider"].as_str().unwrap_or(""),
                                        d["email"].as_str().unwrap_or("")
                                    ),
                                    Tone::Success,
                                );
                            }
                        }
                        (Pending::Someday, ok) => {
                            if !ok {
                                self.push(
                                    t("someday：读写失败", "someday: could not read the list"),
                                    Tone::Warning,
                                );
                            } else if let Some(a) = d["added"].as_str() {
                                self.push(tr!("✓ 已记下备查（不进上下文）：{a} · /someday 查看" | "✓ Kept for reference (never in the context): {a} · /someday lists them"), Tone::Success);
                            } else if let Some(r) = d["removed"].as_str() {
                                self.push(tr!("✓ 已移除：{r}" | "✓ Removed: {r}"), Tone::Success);
                            }
                            if ok {
                                let items: Vec<&Value> = d["items"]
                                    .as_array()
                                    .map(|a| a.iter().collect())
                                    .unwrap_or_default();
                                // kept for the standing panel too
                                self.someday_items = items
                                    .iter()
                                    .map(|it| {
                                        (
                                            it["n"].as_u64().unwrap_or(0),
                                            it["id"].as_str().unwrap_or("").to_string(),
                                            it["createdAt"]
                                                .as_str()
                                                .unwrap_or("")
                                                .chars()
                                                .take(10)
                                                .collect(),
                                            it["text"].as_str().unwrap_or("").to_string(),
                                        )
                                    })
                                    .collect();
                                self.maybe_announce_panel();
                                // the chat list is what a bare /someday asks for; after an add
                                // or a move the panel above the input already shows it
                                let bare = d["added"].as_str().is_none()
                                    && d["removed"].as_str().is_none();
                                if bare {
                                    if items.is_empty() {
                                        self.push(t("备查清单为空 · /someday <想法> 记一条（只是存着，模型看不到）", "Nothing kept yet · /someday <idea> adds one (stored only; the model never sees it)"), Tone::Muted);
                                    }
                                    for it in items.iter().rev().take(30) {
                                        let when = it["createdAt"]
                                            .as_str()
                                            .unwrap_or("")
                                            .chars()
                                            .take(10)
                                            .collect::<String>();
                                        let cwd = it["cwd"].as_str().unwrap_or("");
                                        let folder = cwd.rsplit('/').next().unwrap_or(cwd);
                                        self.push(
                                            tr!(
                                                "{}. [{}] {}  · {}  · /someday rm {}"
                                                    | "{}. [{}] {}  · {}  · /someday rm {}",
                                                it["n"].as_u64().unwrap_or(0),
                                                when,
                                                it["text"].as_str().unwrap_or(""),
                                                folder,
                                                it["n"].as_u64().unwrap_or(0)
                                            ),
                                            Tone::Muted,
                                        );
                                    }
                                }
                            }
                        }
                        (Pending::Alias, true) => {
                            let a = d["alias"].as_str().unwrap_or("").to_string();
                            self.session_alias = a.clone();
                            if d["cleared"] == Value::Bool(true) {
                                self.push(
                                    t("会话别名已清除", "Session alias cleared"),
                                    Tone::Success,
                                );
                            } else {
                                self.push(tr!("✓ 会话别名：{a}（/share 等命令里可直接用它）" | "✓ Session alias: {a} (every command taking a session id accepts it)"), Tone::Success);
                            }
                        }
                        (Pending::Rename, true) => {
                            let name = d["name"].as_str().unwrap_or("").to_string();
                            self.session = name;
                            self.push(t("会话已重命名", "Session renamed"), Tone::Success);
                        }
                        (Pending::Recap, true) => {
                            self.btw_id = None;
                            self.busy = false;
                            let title = self.btw_title.take().unwrap_or_else(|| "一行总结".into());
                            let text = d["text"].as_str().unwrap_or("");
                            if !text.is_empty() {
                                if let Some(viewer) = self.viewer.as_mut()
                                    && viewer.title == title
                                {
                                    viewer.text = text.into();
                                } else {
                                    self.viewer = Some(Viewer::read_only(title, text));
                                }
                            }
                        }
                        (Pending::Context, true) => {
                            let g = |k: &str| d[k].as_u64().unwrap_or(0);
                            let total = g("total").max(1);
                            let window = g("window").max(1);
                            let bar = |tok: u64| {
                                let width = ((tok as f64 / total as f64) * 24.0).round() as usize;
                                format!("{}{}", "█".repeat(width), "·".repeat(24 - width.min(24)))
                            };
                            let pct = d["pct"].as_u64().unwrap_or(0);
                            let text = format!(
                                "上下文构成（估算 token · chars/3.5）\n\n\
                                system   {:>7}  {}\n\
                                skills   {:>7}  {}\n\
                                tools    {:>7}  {}\n\
                                history  {:>7}  {}\n\
                                ─────────────────────\n\
                                合计     {:>7}  / 窗口 {}  ({pct}%)\n\
                                {}",
                                g("system"),
                                bar(g("system")),
                                g("skills"),
                                bar(g("skills")),
                                g("tools"),
                                bar(g("tools")),
                                g("history"),
                                bar(g("history")),
                                total,
                                window,
                                if pct >= 80 {
                                    t(
                                        "⚠ 已超 80%，建议 /compact",
                                        "⚠ Over 80%; /compact is advised",
                                    )
                                } else if pct >= 60 {
                                    t("⚠ 已超 60%", "⚠ Over 60%")
                                } else {
                                    ""
                                }
                            );
                            self.viewer = Some(Viewer::read_only(
                                t("上下文构成", "What the context holds"),
                                text,
                            ));
                        }
                        (Pending::Usage, true) => {
                            let tt = &d["totalTokens"];
                            let mut text = tr!(
                                "总花费 ${:.4} · tokens 入 {} · 出 {}\n\n按模型：\n"
                                    | "Total cost ${:.4} · tokens in {} · out {}\n\nBy model:\n",
                                d["totalCostUsd"].as_f64().unwrap_or(0.0),
                                tt["input"].as_u64().unwrap_or(0),
                                tt["output"].as_u64().unwrap_or(0),
                            );
                            if let Some(models) = d["byModel"].as_array() {
                                for m in models {
                                    text.push_str(&tr!(
                                        "  {:<24} 请求 {:>4} · 输入 {:>7} · 输出 {:>6} · ${:.4}\n" | "  {:<24} requests {:>4} · input {:>7} · output {:>6} · ${:.4}\n",
                                        m["model"].as_str().unwrap_or("?"),
                                        m["requests"].as_u64().unwrap_or(0),
                                        m["input"].as_u64().unwrap_or(0),
                                        m["output"].as_u64().unwrap_or(0),
                                        m["costUsd"].as_f64().unwrap_or(0.0)
                                    ));
                                }
                            }
                            text.push_str(t("\n按会话：\n", "\nBy session:\n"));
                            if let Some(sessions) = d["bySession"].as_array() {
                                for x in sessions {
                                    let name = x["name"].as_str().unwrap_or("");
                                    text.push_str(&tr!(
                                        "  {} {} · 消息 {:>4} · ${:.4}\n"
                                            | "  {} {} · messages {:>4} · ${:.4}\n",
                                        x["id"]
                                            .as_str()
                                            .unwrap_or("?")
                                            .chars()
                                            .take(8)
                                            .collect::<String>(),
                                        if name.is_empty() { "" } else { name },
                                        x["messages"].as_u64().unwrap_or(0),
                                        x["costUsd"].as_f64().unwrap_or(0.0)
                                    ));
                                }
                            }
                            self.viewer = Some(Viewer::read_only(t("使用统计", "Usage"), text));
                        }
                        (Pending::Insights, true) => {
                            let path = d["path"].as_str().unwrap_or("?");
                            self.push(tr!("报告 → {path}" | "insights → {path}"), Tone::Success);
                        }
                        (Pending::AutocompactShow, true) => {
                            let v = d["autocompact"].as_f64().unwrap_or(0.75);
                            let desc = if v <= 0.0 {
                                t("已关闭", "Off").to_string()
                            } else {
                                tr!(
                                    "上下文达窗口 {:.0}% 时触发"
                                        | "Triggers when the context reaches {:.0}% of the window",
                                    v * 100.0
                                )
                            };
                            self.push(
                                tr!("自动压缩：{desc} · /autocompact <N%|0.N|off>"
                                    | "Autocompact: {desc} · /autocompact <N%|0.N|off>"),
                                Tone::Muted,
                            );
                        }
                        (Pending::AutocompactSet, true) => {
                            let v = d["autocompact"].as_f64().unwrap_or(0.0);
                            if v > 0.0 {
                                self.push(
                                    tr!(
                                        "自动压缩阈值 → {:.0}%" | "Autocompact threshold → {:.0}%",
                                        v * 100.0
                                    ),
                                    Tone::Success,
                                );
                            } else {
                                self.push(t("自动压缩已关闭", "Autocompact is off"), Tone::Muted);
                            }
                        }
                        (Pending::Statusline, true) => {
                            if let Some(t) = d["template"].as_str() {
                                self.statusline = Some(t.to_string());
                                self.push(
                                    tr!("状态栏模板已保存并应用"
                                        | "Status-bar template saved and applied"),
                                    Tone::Success,
                                );
                            } else {
                                self.statusline = None;
                                self.push(
                                    t("状态栏已恢复默认", "Status bar back to its default"),
                                    Tone::Muted,
                                );
                            }
                        }
                        (Pending::PresetSave, true) => {
                            self.push(
                                tr!(
                                    "模板已保存（输入框已清空）· /preset {} 可取回" | "Template saved (the input box was cleared) · /preset {} brings it back",
                                    d["name"].as_str().unwrap_or("")
                                ),
                                Tone::Success,
                            );
                        }
                        (Pending::PresetList, true) => {
                            let items: Vec<PickItem> = d["presets"]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|p| {
                                            Some(PickItem {
                                                group: String::new(),
                                                label: p["name"].as_str()?.to_string(),
                                                note: p["preview"]
                                                    .as_str()
                                                    .unwrap_or("")
                                                    .to_string(),
                                                warn: false,
                                                current: false,
                                                id: p["name"].as_str()?.to_string(),
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            if items.is_empty() {
                                self.push(
                                    t("暂无模板 · /preset save <name> 保存当前输入", "No templates yet · /preset save <name> saves what is in the input box"),
                                    Tone::Muted,
                                );
                            } else {
                                self.picker = Some(Picker::new(PickerKind::Preset, items));
                            }
                        }
                        (Pending::PresetGet, true) => {
                            if let Some(text) = d["text"].as_str() {
                                self.input = text.chars().collect();
                                self.cursor = self.input.len();
                                self.push(
                                    t("模板已填入（未发送）· 检查后 alt+s 发送", "Template filled in (not sent) · check it, then alt+s to send"),
                                    Tone::Success,
                                );
                            }
                        }
                        (Pending::PermissionsList, true) => {
                            let items: Vec<PickItem> = d["allow"]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|r| {
                                            Some(PickItem {
                                                group: String::new(),
                                                label: r["rule"].as_str()?.to_string(),
                                                note: r["note"].as_str().unwrap_or("").to_string(),
                                                warn: false,
                                                current: false,
                                                id: r["rule"].as_str()?.to_string(),
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            if items.is_empty() {
                                self.push(
                                    t("暂无允许规则 · /permissions add [global] tool:diff|path:src|bash:git status", "No allow rules yet · /permissions add [global] tool:diff|path:src|bash:git status"),
                                    Tone::Muted,
                                );
                            } else {
                                self.picker = Some(Picker::new(PickerKind::Permissions, items));
                            }
                        }
                        (Pending::PermissionsAdd, true) => {
                            self.push(
                                tr!(
                                    "规则已添加并生效（共 {} 条）→ {}"
                                        | "Rule added and in effect ({} in all) → {}",
                                    d["allow"].as_array().map(|a| a.len()).unwrap_or(0),
                                    d["path"].as_str().unwrap_or("config.json")
                                ),
                                Tone::Success,
                            );
                        }
                        (Pending::PermissionsAddGlobal, true) => {
                            self.push(
                                tr!(
                                    "规则已加入全局配置，所有项目生效 → {}"
                                        | "Rule added globally, in effect in every project → {}",
                                    d["path"].as_str().unwrap_or("config.json")
                                ),
                                Tone::Success,
                            );
                        }
                        // a later segment's rule of the same "a"/"g" press: saved, not re-announced
                        (Pending::PermissionsAddQuiet, true) => {}

                        (Pending::Import, true) => {
                            let imported: Vec<&str> = d["imported"]
                                .as_array()
                                .map(|a| a.iter().filter_map(Value::as_str).collect())
                                .unwrap_or_default();
                            let mut text = tr!(
                                "已导入 {} 条允许规则" | "Imported {} allow rules",
                                imported.len()
                            );
                            for r in &imported {
                                text.push_str(&format!("\n  + {r}"));
                            }
                            let skipped = d["skipped"].as_array().cloned().unwrap_or_default();
                            if !skipped.is_empty() {
                                text.push_str(&tr!(
                                    "\n未能转换 {} 条：" | "\nCould not convert {}:",
                                    skipped.len()
                                ));
                                for s in &skipped {
                                    text.push_str(&format!(
                                        "\n  - {} （{}）",
                                        s["raw"].as_str().unwrap_or("?"),
                                        s["reason"].as_str().unwrap_or("?")
                                    ));
                                }
                            }
                            let tone = if imported.is_empty() {
                                Tone::Muted
                            } else {
                                Tone::Success
                            };
                            self.push(text, tone);
                        }
                        (Pending::PermissionsRemove, true) => {
                            self.push(t("规则已移除", "Rule removed"), Tone::Muted);
                        }
                        (Pending::Trust, true) => {
                            let yes = d["trusted"].as_bool().unwrap_or(false);
                            let root = d["root"].as_str().unwrap_or("?");
                            self.push(
                                format!(
                                    "{} {root}",
                                    if yes {
                                        t("✓ 已信任", "✓ Trusted")
                                    } else {
                                        t("✗ 不信任", "✗ Not trusted")
                                    }
                                ),
                                Tone::Success,
                            );
                            if d["reload"].as_bool().unwrap_or(false) {
                                // hooks / MCP / rules are wired at startup: respawn serve, same session
                                if self.busy || self.session_full.is_empty() {
                                    self.push(
                                        t(
                                            "回合结束后 /restart 生效",
                                            "Takes effect on /restart, after the turn ends",
                                        ),
                                        Tone::Muted,
                                    );
                                } else {
                                    self.request_restart();
                                }
                            }
                        }
                        (Pending::TrustStatus, true) => {
                            self.push(
                                d["line"].as_str().unwrap_or(t("配置：?", "Config: ?")),
                                Tone::Muted,
                            );
                            let gated: Vec<String> = d["gated"]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|x| x.as_str().map(String::from))
                                        .collect()
                                })
                                .unwrap_or_default();
                            match d["root"].as_str() {
                                None => self.push(t("当前目录没有项目配置层", "This directory has no project config layer"), Tone::Muted),
                                Some(_) if gated.is_empty() => {
                                    self.push(t("项目配置里没有需要信任的项（hooks/permissions/mcpServers/extraDirs）", "The project config has nothing that needs trusting (hooks/permissions/mcpServers/extraDirs)"), Tone::Muted)
                                }
                                Some(root) => {
                                    let root = root.to_string();
                                    self.ask_trust(&root, &gated, &[]);
                                }
                            }
                        }
                        (Pending::ConfigShow, true) => {
                            let path = d["path"].as_str().unwrap_or("?").to_string();
                            let cfg =
                                serde_json::to_string_pretty(&d["config"]).unwrap_or_default();
                            // layered: list every file that fed the merged view
                            let mut head = String::new();
                            if let Some(line) = d["line"].as_str() {
                                head.push_str(line);
                                head.push('\n');
                            }
                            for src in d["sources"].as_array().into_iter().flatten() {
                                let mark = if src["error"].is_string() {
                                    "✗"
                                } else if src["exists"].as_bool().unwrap_or(false) {
                                    "✓"
                                } else {
                                    "—"
                                };
                                head.push_str(&format!(
                                    "  {mark} {:<7} {}\n",
                                    src["scope"].as_str().unwrap_or("?"),
                                    src["path"].as_str().unwrap_or("?")
                                ));
                            }
                            if head.is_empty() {
                                head = format!("{path}\n");
                            }
                            self.viewer = Some(Viewer::read_only(
                                t("配置", "Config"),
                                tr!(
                                    "{head}\n合并结果：\n{cfg}\n\n（全局 {path}；项目共享 .tango/config.json 随仓库提交，个人 .tango/config.local.json 不进 git）"
                                        | "{head}\nMerged result:\n{cfg}\n\n(global {path}; the shared project .tango/config.json is committed with the repo, the personal .tango/config.local.json stays out of git)"
                                ),
                            ));
                        }
                        (Pending::Version, true) => {
                            self.push(version_text(d), Tone::Muted);
                        }
                        (Pending::GitState, _) => {
                            // {inside, dirty, ahead, branch, sig}: what the idle rule's labels show
                            self.git_dirty = r.data["dirty"].as_bool() == Some(true);
                            self.git_ahead = r.data["ahead"].as_u64().is_some_and(|n| n > 0);
                            self.git_sig = r.data["sig"].as_str().map(str::to_string);
                            // the refresh that ends a commit-family turn: a tree identical to
                            // the turn's start means nothing of this work was committed — retire
                            // the commit label until the tree changes (the dirt left over is
                            // other sessions' WIP, which /commit rightly leaves alone)
                            if !self.busy
                                && let Some(before) = self.commit_turn_sig.take()
                                && self.git_sig.as_deref() == Some(before.as_str())
                            {
                                self.commit_judged_sig = self.git_sig.clone();
                            }
                        }
                        (Pending::GitCommit, ok) => {
                            if ok {
                                let short = d["short"].as_str().unwrap_or("");
                                let message = d["message"].as_str().unwrap_or("");
                                self.push(
                                    tr!("✓ 已提交 {short}：{message}"
                                        | "✓ committed {short}: {message}"),
                                    Tone::Success,
                                );
                            } else {
                                self.push(
                                    format!("commit: {}", r.error.as_deref().unwrap_or("?")),
                                    Tone::Error,
                                );
                            }
                            self.refresh_git_state(serve);
                        }
                        (Pending::GitPush, ok) => {
                            if ok {
                                self.push(
                                    t("✓ 已推送到远端", "✓ pushed to the remote"),
                                    Tone::Success,
                                );
                            } else {
                                self.push(
                                    format!("push: {}", r.error.as_deref().unwrap_or("?")),
                                    Tone::Error,
                                );
                            }
                            self.refresh_git_state(serve);
                        }
                        (Pending::Shell, ok) => {
                            if ok {
                                let output = d["output"].as_str().unwrap_or("").to_string();
                                let code = d["code"].as_i64().unwrap_or(0);
                                let tone = if code == 0 {
                                    Tone::Muted
                                } else {
                                    Tone::Warning
                                };
                                let lines = output.lines().filter(|l| !l.trim().is_empty()).count();
                                let head =
                                    output.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                                let summary = if output.trim().is_empty() {
                                    tr!("（无输出 · 退出码 {code}）" | "(no output · exit {code})")
                                } else if lines > 1 {
                                    let more = lines - 1;
                                    tr!("{head} …（还有 {more} 行 · 双击查看 · 退出码 {code}）"
                                        | "{head} … ({more} more lines · double-click · exit {code})")
                                } else {
                                    format!("{head}  (exit {code})")
                                };
                                self.push_tool(summary, tone, Some(output));
                            } else {
                                self.push(
                                    format!("shell: {}", r.error.as_deref().unwrap_or("?")),
                                    Tone::Error,
                                );
                            }
                        }
                        (Pending::Pwd, true) => {
                            let cwd = d["cwd"].as_str().unwrap_or("?");
                            self.push(format!("cwd {cwd}"), Tone::Muted);
                        }
                        (Pending::Cd, true) => {
                            let cwd = d["cwd"].as_str().unwrap_or("?").to_string();
                            self.serve_cwd = Some(std::path::PathBuf::from(&cwd));
                            self.serve_branch = d["branch"].as_str().unwrap_or("").to_string();
                            // notes are per directory: switch to the new directory's
                            self.todos
                                .retain(|t| !matches!(t.kind, TodoKind::Note { .. }));
                            self.notes_loaded = false;
                            self.load_notes();
                            // problem paths are relative to the directory just left
                            self.problems.clear();
                            self.problems_sel = 0;
                            self.push(format!("cwd → {cwd}"), Tone::Success);
                            // another directory is another repo: the labels follow, and a
                            // verdict about the old repo's tree means nothing here
                            self.commit_turn_sig = None;
                            self.commit_judged_sig = None;
                            self.refresh_git_state(serve);
                        }
                        (Pending::Cwds, true) => {
                            let dirs = d["dirs"]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|v| v.as_str().map(str::to_string))
                                        .collect::<Vec<_>>()
                                })
                                .unwrap_or_default();
                            self.open_cwd_picker(&dirs);
                        }
                        (Pending::AddDir, true) => {
                            let n = d["extraDirs"].as_array().map(|a| a.len()).unwrap_or(0);
                            let path = d["path"].as_str().unwrap_or("config.json");
                            self.push(
                                tr!("额外可写目录已保存（共 {n} 个）→ {path}"
                                    | "Extra writable directories saved ({n} in all) → {path}"),
                                Tone::Success,
                            );
                        }
                        (Pending::Init, true) => {
                            let path = d["path"].as_str().unwrap_or("AGENTS.md");
                            self.push(
                                tr!("已生成 {path} · 编辑补全后自动生效"
                                    | "Wrote {path} · takes effect as you edit it"),
                                Tone::Success,
                            );
                        }
                        (Pending::Doctor, true) => {
                            let mut text =
                                t("环境体检：\n\n", "Environment check:\n\n").to_string();
                            if let Some(checks) = d["checks"].as_array() {
                                for c in checks {
                                    let ok = c["ok"].as_bool().unwrap_or(false);
                                    let mark = if ok { "✓" } else { "✗" };
                                    let name = c["name"].as_str().unwrap_or("?");
                                    // a multi-line finding (the no-key how-to) keeps its lines, indented under the first
                                    let width = name
                                        .chars()
                                        .map(|ch| if ch as u32 > 0x2e7f { 2 } else { 1 })
                                        .sum::<usize>()
                                        + 6;
                                    let detail = c["detail"]
                                        .as_str()
                                        .unwrap_or("")
                                        .replace('\n', &format!("\n{}", " ".repeat(width)));
                                    text.push_str(&format!("  {mark} {name}  {detail}\n"));
                                }
                            }
                            self.viewer = Some(Viewer::read_only("doctor", text));
                        }
                        (Pending::Snapshot, true) => {
                            self.viewer = Some(Viewer::read_only("snapshot", snapshot_text(d)));
                        }
                        (Pending::SnapshotAsk, true) => {
                            self.push(
                                tr!(
                                    "已记住 · 启动时不再询问（config.json snapshotAsk: false · /snapshot 随时可清）" | "Remembered · no launch question anymore (config.json snapshotAsk: false · /snapshot prune any time)"
                                ),
                                Tone::Muted,
                            );
                        }
                        (Pending::DebugZip, true) => {
                            let path = d["path"].as_str().unwrap_or("?");
                            self.push(
                                tr!("诊断包 → {path}（不含密钥）"
                                    | "Diagnostics bundle → {path} (no secrets inside)"),
                                Tone::Success,
                            );
                        }
                        (Pending::Plan, true) => {
                            self.plan_mode = d["plan"].as_bool().unwrap_or(false);
                            if d.get("modelHome").is_some() {
                                self.model_home = d["modelHome"].as_str().unwrap_or("").to_string();
                            }
                            if d.get("modelGroup").is_some() {
                                self.model_group = d["modelGroup"]
                                    .as_str()
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string);
                            }
                            self.model_flash_until = None;
                            // roles.plan may have switched the model (and switches it back)
                            if let Some(m) = d["model"].as_str()
                                && m != self.model
                            {
                                self.display_model(m.into());
                                self.push(tr!("模型 → {m}" | "model → {m}"), Tone::Muted);
                            }
                            if let Some(w) = d["warning"].as_str() {
                                self.push(w.to_string(), Tone::Error);
                            }
                            self.push(
                                if self.plan_mode {
                                    t("PLAN 模式开启 · 只读研究，写操作将被拒绝 · /plan 恢复", "PLAN mode is on · read-only research, writes are refused · /plan to switch back")
                                } else {
                                    t("PLAN 模式关闭 · 可以执行修改了", "PLAN mode is off · changes can be made again")
                                },
                                if self.plan_mode {
                                    Tone::Badge
                                } else {
                                    Tone::Muted
                                },
                            );
                        }
                        (Pending::Effort, true) => {
                            self.effort = d["effort"].as_str().unwrap_or("off").into();
                            self.remember_effort();
                            if d.get("efforts").is_some() {
                                self.efforts = Self::string_array(&d["efforts"]);
                            }
                            let choices = self.efforts.join(" · ");
                            // bare /effort asks `status`, which also carries the model: show what there is to pick
                            if d.get("model").is_some() {
                                self.push(
                                    if self.efforts.is_empty() {
                                        tr!("推理力度：{} · 这个模型没有可选档位" | "Reasoning effort: {} · this model has no levels to choose", self.effort)
                                    } else {
                                        tr!("推理力度：{} · 可选 {choices} · off" | "Reasoning effort: {} · choose from {choices} · off", self.effort)
                                    },
                                    Tone::Muted,
                                );
                            } else {
                                self.push(
                                    tr!("推理力度 → {}" | "Reasoning effort → {}", self.effort),
                                    Tone::Muted,
                                );
                            }
                        }
                        (Pending::Memory, true) => {
                            let text = d["text"].as_str().unwrap_or("");
                            let path = d["path"].as_str().unwrap_or("AGENTS.md");
                            let body = if text.trim().is_empty() {
                                tr!(
                                    "（空）\n\n用 /remember <一句话> 添加，或 ctrl+e 直接编辑 {path}"
                                        | "(empty)\n\nAdd with /remember <one sentence>, or edit {path} directly with ctrl+e"
                                )
                            } else {
                                text.to_string()
                            };
                            let mut viewer = Viewer::new(
                                tr!("长期记忆 · {path}" | "Long-term memory · {path}"),
                                body,
                            );
                            viewer.prompt_state = None;
                            self.viewer = Some(viewer);
                        }
                        (Pending::Remember, true) => {
                            let line = d["remembered"].as_str().unwrap_or("");
                            self.push(
                                tr!("已记住：{line}（全部会话生效）"
                                    | "Remembered: {line} (applies to every session)"),
                                Tone::Success,
                            );
                        }
                        (Pending::Skills, true) => {
                            let items: Vec<PickItem> = d["skills"]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|sk| {
                                            Some(PickItem {
                                                group: String::new(),
                                                label: format!(
                                                    "{} [{}]",
                                                    sk["name"].as_str()?,
                                                    sk["scope"].as_str().unwrap_or("?")
                                                ),
                                                note: sk["description"]
                                                    .as_str()
                                                    .unwrap_or("")
                                                    .to_string(),
                                                warn: false,
                                                current: false,
                                                id: sk["path"].as_str()?.to_string(),
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            if items.is_empty() {
                                self.push(t("暂无技能 · /save-as-skill 从会话蒸馏", "No skills yet · /save-as-skill distils one from this session"), Tone::Muted);
                            } else {
                                self.picker = Some(Picker::new(PickerKind::Skills, items));
                            }
                        }
                        (Pending::Steer, ok) => {
                            let qs = self.steering.remove(&id).unwrap_or_default();
                            if qs.is_empty() {
                            } else if ok && d["steered"] == json!(true) {
                                let head: String = match qs.as_slice() {
                                    [q] => q
                                        .label
                                        .clone()
                                        .unwrap_or(q.text.clone())
                                        .lines()
                                        .next()
                                        .unwrap_or("")
                                        .chars()
                                        .take(40)
                                        .collect(),
                                    many => tr!("{} 条排队" | "{} queued prompts", many.len()),
                                };
                                self.push(
                                    tr!("↳ 已插进来，接着处理：{head}"
                                        | "↳ Steered in; continuing with it: {head}"),
                                    Tone::Success,
                                );
                            } else {
                                // no prompt to steer after all (it just ended, or it was an
                                // auto-started turn): the words wait in the queue, first in line,
                                // and go out at once when nothing runs
                                for (i, q) in qs.into_iter().enumerate() {
                                    self.local_queue.insert(i, q);
                                }
                                if !self.busy {
                                    self.turn_over(serve);
                                }
                            }
                        }
                        (k @ (Pending::Goal | Pending::GoalSet), true) => {
                            match d["goal"].as_str() {
                                Some(g) if !g.is_empty() => {
                                    self.goal_text = Some(g.to_string());
                                    let g = g.to_string();
                                    if matches!(k, Pending::GoalSet) {
                                        // the context already holds the goal's why; one prompt sets it going
                                        self.commit_prompt(
                                            serve,
                                            &goal_kickoff(&g),
                                            Some(tr!("开始：{g}" | "Go: {g}")),
                                        );
                                    }
                                    let max = d["maxRounds"].as_u64().unwrap_or(20);
                                    if max == 0 {
                                        self.push(
                                        tr!("● goal：{g} · 自动继续不限轮数 · /goal off 停止" | "● goal: {g} · unlimited auto-continuations · /goal off stops it"),
                                        Tone::Success,
                                    );
                                    } else {
                                        self.push(
                                        tr!("● goal：{g} · 自动继续上限 {max} 轮 · /goal off 停止" | "● goal: {g} · up to {max} automatic continuations · /goal off stops it"),
                                        Tone::Success,
                                    );
                                    }
                                }
                                _ => {
                                    self.goal_text = None;
                                    self.push(t("goal 已清除", "goal cleared"), Tone::Muted);
                                }
                            }
                        }
                        (Pending::Loop, true) => {
                            if let Some(p) = d["loop"].as_str() {
                                let every = d["everySec"].as_u64().unwrap_or(0);
                                let nice = if every % 3600 == 0 {
                                    format!("{}h", every / 3600)
                                } else if every % 60 == 0 {
                                    format!("{}m", every / 60)
                                } else {
                                    format!("{every}s")
                                };
                                self.push(
                                    tr!("● loop 每 {nice}：{p} · /loop off 停"
                                        | "● loop every {nice}: {p} · /loop off stops it"),
                                    Tone::Success,
                                );
                            } else {
                                self.push(t("loop 已停止", "loop stopped"), Tone::Muted);
                            }
                        }
                        (Pending::Worktree, true) => {
                            if let Some(list) = d["worktrees"].as_array() {
                                let here = self
                                    .serve_cwd
                                    .as_ref()
                                    .map(|c| Self::worktree_key(&c.to_string_lossy()));
                                let items: Vec<PickItem> = list
                                    .iter()
                                    .filter_map(|w| {
                                        let path = w["path"].as_str().unwrap_or("");
                                        let dirty = w["dirty"].as_i64().unwrap_or(-1);
                                        let state = if dirty > 0 {
                                            tr!("未提交 {dirty}" | "{dirty} uncommitted")
                                        } else if dirty == 0 {
                                            t("干净", "clean").to_string()
                                        } else {
                                            // -1: git could not say (the checkout is gone)
                                            t("未知", "unknown").to_string()
                                        };
                                        Some(PickItem {
                                            group: String::new(),
                                            // two columns the renderer splits apart: name, then the rest
                                            label: format!(
                                                "{}\u{1}{}\u{1}{}\u{1}{}",
                                                w["name"].as_str()?,
                                                w["branch"].as_str().unwrap_or("?"),
                                                state,
                                                Self::ago_text(
                                                    w["createdAt"].as_str().unwrap_or("")
                                                )
                                            ),
                                            note: path.to_string(),
                                            warn: dirty > 0,
                                            current: here.as_deref()
                                                == Some(Self::worktree_key(path)).as_deref(),
                                            id: w["name"].as_str()?.to_string(),
                                        })
                                    })
                                    .collect();
                                if items.is_empty() {
                                    self.push(
                                        t(
                                            "暂无 worktree · /worktree new <name> 创建",
                                            "No worktrees yet · /worktree new <name> creates one",
                                        ),
                                        Tone::Muted,
                                    );
                                } else {
                                    self.picker = Some(Picker::new(PickerKind::Worktree, items));
                                }
                            } else if d.get("merged").is_some() {
                                let ok = d["merged"].as_bool().unwrap_or(false);
                                self.push(
                                    if ok {
                                        t("已合并回主工作区", "Merged back into the main worktree")
                                            .to_string()
                                    } else {
                                        tr!(
                                            "合并输出：{}" | "Merge output: {}",
                                            d["output"]
                                                .as_str()
                                                .unwrap_or("")
                                                .chars()
                                                .take(300)
                                                .collect::<String>()
                                        )
                                    },
                                    if ok { Tone::Success } else { Tone::Warning },
                                );
                            } else if d.get("removed").is_some() {
                                self.push(t("worktree 已删除", "worktree removed"), Tone::Muted);
                            } else if let Some(p) = d["path"].as_str() {
                                self.push(
                                    tr!("worktree 已创建 → {p}" | "worktree created → {p}"),
                                    Tone::Success,
                                );
                                // a fresh worktree is where the work happens: move the
                                // session into it (the footer follows via /cd)
                                self.cd_to(p, serve);
                            }
                        }
                        (Pending::Bg, true) => {
                            let t = &d["task"];
                            self.push(
                                tr!(
                                    "● 后台任务 {} 已启动（worktree 隔离）· /tasks 查看" | "● Background task {} started (in its own worktree) · /tasks to see it",
                                    t["id"].as_str().unwrap_or("?")
                                ),
                                Tone::Success,
                            );
                            // the new task shows up in the Background Center at once
                            self.request_background_list(serve, false);
                        }
                        (Pending::BackgroundList { open }, true) => {
                            match d["items"].as_array() {
                                Some(list) => {
                                    self.background_items.clear();
                                    for v in list {
                                        if let Ok(item) =
                                            serde_json::from_value::<BgWorkItem>(v.clone())
                                        {
                                            self.background_items.insert(item.uid.clone(), item);
                                        }
                                    }
                                }
                                None => {
                                    // a malformed envelope keeps the last good cache:
                                    // wiping it would blank the badge and the panel on a
                                    // serve hiccup
                                    self.push(
                                        tr!(
                                            "error: background_list 回复缺 items 数组 · 保留上一次列表"
                                            | "error: background_list reply has no items array · keeping the previous list"
                                        ),
                                        Tone::Error,
                                    );
                                }
                            }
                            self.background_normalize_sel();
                            if open {
                                // this request asked for the manager; only here does it open
                                self.close_other_managers(Manager::Background);
                                self.background_manage = true;
                                self.viewer = None;
                                self.background_sel = 0;
                                self.background_scroll = 0;
                            }
                        }
                        (Pending::BackgroundShow, true) => {
                            // validate the reply BEFORE replacing the cached row: a
                            // malformed reply (no item object, no log string) must
                            // not wipe the cache's valid log path, or the next 日志
                            // press refuses locally instead of retrying
                            let Ok(item) = serde_json::from_value::<BgWorkItem>(d.clone()) else {
                                self.push(
                                    t(
                                        "error: background_show 回复缺任务对象",
                                        "error: background_show reply has no item object",
                                    )
                                    .to_string(),
                                    Tone::Error,
                                );
                                return;
                            };
                            // a reply without a string `log` is a protocol break — an
                            // error, not a silently blank viewer; `log: ""` is a real,
                            // legitimate empty tail
                            let log = match d["log"].as_str() {
                                Some(log) => log,
                                None => {
                                    self.push(
                                        t(
                                            "error: background_show 回复缺 log 字段",
                                            "error: background_show reply has no log string",
                                        ),
                                        Tone::Error,
                                    );
                                    return;
                                }
                            };
                            self.background_items.insert(item.uid.clone(), item.clone());
                            let title = tr!(
                                "日志 · {}" | "Log · {}",
                                if item.id.is_empty() { &item.uid } else { &item.id }
                            );
                            let text = if log.is_empty() {
                                t("没有输出", "(no output)").to_string()
                            } else {
                                log.to_string()
                            };
                            self.viewer = Some(Viewer::read_only(title, text));
                        }
                        (Pending::BackgroundStop, true) => {
                            if let Ok(item) = serde_json::from_value::<BgWorkItem>(d.clone()) {
                                self.background_items.insert(item.uid.clone(), item.clone());
                                self.background_normalize_sel();
                                let id = if item.id.is_empty() { &item.uid } else { &item.id };
                                // only a row that actually left running claims success: a
                                // worker without a stop command, a process already gone, an
                                // item that was already finished each get the truth instead
                                let note = d["note"].as_str().unwrap_or("").trim();
                                let with_note = |base: String| -> String {
                                    if note.is_empty() {
                                        base
                                    } else {
                                        format!("{base} · {note}")
                                    }
                                };
                                let (text, tone) = match item.status {
                                    BgStatus::Stopped if note.is_empty() => (
                                        tr!("已停止后台项 {id}" | "Stopped background item {id}", id = id),
                                        Tone::Success,
                                    ),
                                    BgStatus::Running => (
                                        with_note(tr!(
                                            "后台项 {id} 未停止" | "Background item {id} was not stopped",
                                            id = id
                                        )),
                                        Tone::Warning,
                                    ),
                                    BgStatus::Done => (
                                        with_note(tr!(
                                            "后台项 {id} 已完成，无需停止" | "Background item {id} already finished; nothing to stop",
                                            id = id
                                        )),
                                        Tone::Muted,
                                    ),
                                    BgStatus::Failed => (
                                        with_note(tr!(
                                            "后台项 {id} 已失败，无需停止" | "Background item {id} already failed; nothing to stop",
                                            id = id
                                        )),
                                        Tone::Muted,
                                    ),
                                    BgStatus::Stopped => (
                                        with_note(tr!(
                                            "后台项 {id} 已停止，无需操作" | "Background item {id} was already stopped; nothing to do",
                                            id = id
                                        )),
                                        Tone::Muted,
                                    ),
                                    BgStatus::Unknown => (
                                        with_note(tr!(
                                            "后台项 {id} 状态未知，未停止" | "Background item {id} has an unknown status; nothing was stopped",
                                            id = id
                                        )),
                                        Tone::Muted,
                                    ),
                                };
                                self.push(text, tone);
                            } else {
                                self.push(
                                    t(
                                        "error: background_stop 回复缺任务对象",
                                        "error: background_stop reply has no item object",
                                    )
                                    .to_string(),
                                    Tone::Error,
                                );
                            }
                        }
                        (Pending::BackgroundMarkRead, true) => {
                            // the row moves (新的完成 → 历史): remember what the ❯ sits on
                            // so the number follows that uid instead of landing on another
                            let sel = self.background_sel;
                            let kept = self.background_visible_uids().get(sel).cloned();
                            if let Some(marked) = d["marked"].as_array() {
                                for uid in marked.iter().filter_map(|v| v.as_str()) {
                                    if let Some(item) = self.background_items.get_mut(uid) {
                                        item.unread = false;
                                    }
                                }
                            }
                            let uids = self.background_visible_uids();
                            self.background_sel = kept
                                .and_then(|u| uids.iter().position(|x| *x == u))
                                .unwrap_or_else(|| sel.min(uids.len().saturating_sub(1)));
                        }
                        (Pending::BackgroundReconcile, _) => {
                            self.finish_background_reconcile(serve, ok, d);
                        }
                        (Pending::StopTask, true) => {
                            self.push(t("后台任务已停止", "Background task stopped"), Tone::Muted);
                            // the badge cache still counts the task as running: refresh it
                            // the cache-only way (the panel stays as it is), like the /bg
                            // start result
                            self.request_background_list(serve, false);
                        }
                        (Pending::AgentsShow, true) => {
                            let mut text =
                                t("角色模型路由：\n\n", "Model per role:\n\n").to_string();
                            let driver = d["driver"].as_str().unwrap_or("?");
                            let get = |k: &str| -> String {
                                let v = &d["roles"][k];
                                if let Some(s) = v.as_str() {
                                    return s.to_string();
                                }
                                if let Some(a) = v.as_array() {
                                    let s = a
                                        .iter()
                                        .filter_map(|x| x.as_str())
                                        .collect::<Vec<_>>()
                                        .join(", ");
                                    if !s.is_empty() {
                                        return s;
                                    }
                                }
                                driver.to_string()
                            };
                            for (role, note) in [
                                (
                                    "driver",
                                    t("主会话（立即生效）", "The main session (at once)"),
                                ),
                                (
                                    "subagent",
                                    t(
                                        "/subagent、/bg 与 task 工具默认",
                                        "Default for /subagent, /bg and the task tool",
                                    ),
                                ),
                                (
                                    "longContext",
                                    t("/bg --long 长上下文", "/bg --long (long context)"),
                                ),
                                (
                                    "plan",
                                    t(
                                        "plan 模式期间切换到它，退出后换回",
                                        "Used while plan mode is on; the previous one comes back after",
                                    ),
                                ),
                            ] {
                                text.push_str(&format!("  {role:<12} {} · {note}\n", get(role)));
                            }
                            if let Some(g) = d["groups"].as_object().filter(|g| !g.is_empty()) {
                                text.push_str(t(
                                    "\n模型组（失败后按顺序换）：\n\n",
                                    "\nModel groups (tried in order after a failure):\n\n",
                                ));
                                for (name, list) in g {
                                    let ids = list
                                        .as_array()
                                        .map(|a| {
                                            a.iter()
                                                .filter_map(|v| v.as_str())
                                                .collect::<Vec<_>>()
                                                .join(" → ")
                                        })
                                        .unwrap_or_default();
                                    text.push_str(&format!("  {name:<12} {ids}\n"));
                                }
                            }
                            text.push_str(t("\n/agents <role> <model> 设置\n\n子 agent（模型用 task 工具派活）：\n\n", "\nSet with /agents <role> <model>\n\nSub-agents (the model delegates to them with the task tool):\n\n"));
                            for a in d["subAgents"].as_array().into_iter().flatten() {
                                let model = a["model"].as_str().filter(|m| !m.is_empty());
                                text.push_str(&format!(
                                    "  {:<12} {}{} · {}\n",
                                    a["name"].as_str().unwrap_or("?"),
                                    if a["readonly"].as_bool() == Some(true) {
                                        t("只读", "read-only")
                                    } else {
                                        t("可写", "writable")
                                    },
                                    model.map(|m| format!(" · {m}")).unwrap_or_default(),
                                    a["description"].as_str().unwrap_or("")
                                ));
                            }
                            text.push_str(t(
                                "\nconfig.json 的 subAgents 可自定义",
                                "\nconfig.json's subAgents can change them",
                            ));
                            self.viewer = Some(Viewer::read_only("agents", text));
                        }
                        (Pending::AgentsSet, true) => {
                            self.push(t("角色模型已保存", "Model per role saved"), Tone::Success);
                        }
                        (Pending::Subtask, true) => {
                            let t = &d["task"];
                            self.push(
                                tr!(
                                    "⑂ 子代理 {} 已派出（独立 worktree）· 摘要将写回本会话" | "⑂ Sub-agent {} sent out (in its own worktree) · its summary will be written back here",
                                    t["id"].as_str().unwrap_or("?")
                                ),
                                Tone::Subagent,
                            );
                        }
                        (Pending::McpList, true) => {
                            self.render_mcp_list(d);
                        }
                        (Pending::McpAdd, true) => {
                            let auth = d["auth"].as_str().unwrap_or("none");
                            let id = d["added"].as_str().unwrap_or("?");
                            if auth != "none" {
                                self.push(
                                    tr!("已添加 MCP {id} · 还需要：{auth}"
                                        | "Added MCP {id} · still needed: {auth}"),
                                    Tone::Warning,
                                );
                            } else {
                                self.push(tr!("已添加 MCP {id}" | "Added MCP {id}"), Tone::Success);
                            }
                            self.push(
                                t(
                                    "/restart 后连接并加载工具",
                                    "It connects and loads its tools after /restart",
                                )
                                .to_string(),
                                Tone::Muted,
                            );
                        }
                        (Pending::PluginsList, true) => {
                            let mut text = t("本地插件：\n\n", "Local plugins:\n\n").to_string();
                            if let Some(list) = d["plugins"].as_array() {
                                for p in list {
                                    let enabled = p["enabled"].as_bool().unwrap_or(false);
                                    text.push_str(&format!(
                                        "  {} · {} · {}\n",
                                        p["name"].as_str().unwrap_or("?"),
                                        p["description"].as_str().unwrap_or(""),
                                        if enabled {
                                            t("启用", "enabled")
                                        } else {
                                            t(
                                                "停用（plugin.json enabled:false）",
                                                "disabled (plugin.json enabled:false)",
                                            )
                                        }
                                    ));
                                }
                            }
                            if text.trim() == t("本地插件：", "Local plugins:") {
                                text.push_str(t(
                                    "  （无）· 放 ~/.tango/plugins/<名>/plugin.json",
                                    "  (none) · put one at ~/.tango/plugins/<name>/plugin.json",
                                ));
                            }
                            self.viewer = Some(Viewer::read_only("plugins", text));
                        }
                        (Pending::History, true) => self.load_history(d),
                        (Pending::Language, true) => {
                            self.language = d["language"]
                                .as_str()
                                .and_then(crate::lang::parse_language)
                                .unwrap_or(crate::lang::Language::Auto);
                            // /language is a wish for this run as much as for the next: --language
                            // no longer overrides it, and /restart passes it along
                            self.language_pinned = false;
                            crate::lang::set(self.language.resolve());
                            self.push(
                                match self.language {
                                    crate::lang::Language::Auto => tr!(
                                        "界面语言 → auto · 当前 {}" | "Language → auto · now {}",
                                        if crate::lang::is_zh() {
                                            "中文"
                                        } else {
                                            "English"
                                        }
                                    ),
                                    crate::lang::Language::Zh => {
                                        tr!("界面语言 → 中文" | "Language → 中文")
                                    }
                                    crate::lang::Language::En => {
                                        tr!("界面语言 → English" | "Language → English")
                                    }
                                },
                                Tone::Muted,
                            );
                        }
                        (Pending::Theme, true) => {
                            self.theme = Theme::resolve(
                                d["theme"].as_str(),
                                std::env::var("COLORFGBG").ok().as_deref(),
                                crate::termbg::detected(),
                            );
                            self.push(
                                tr!(
                                    "主题 → {}" | "theme → {}",
                                    d["theme"].as_str().unwrap_or("auto")
                                ),
                                Tone::Muted,
                            );
                        }
                        (Pending::Mouse, true) => {
                            self.mouse = d["mouse"].as_bool().unwrap_or(true);
                            self.push(
                                format!("mouse → {}", if self.mouse { "on" } else { "off" }),
                                Tone::Muted,
                            );
                        }
                        (Pending::NvimViewer, true) => {
                            self.nvim_preference = d["nvimViewer"].as_str().unwrap_or("ask").into();
                            self.push(
                                t("Neovim 只读偏好已保存", "Neovim read-only preference saved"),
                                Tone::Muted,
                            );
                        }
                        (Pending::Discuss, false) => {
                            // nothing was opened and nothing was sent: the half-typed line goes
                            // back to the box, model selector and all, to be corrected
                            if let Some(draft) = self.discuss_draft.take() {
                                self.input = format!("/discuss {draft}").chars().collect();
                                self.cursor = self.input.len();
                            }
                            if let Some(help) = d["help"].as_str().filter(|help| !help.is_empty()) {
                                self.input_note = Some(InputNote {
                                    text: help.to_string(),
                                    ..Default::default()
                                });
                            } else {
                                self.push(
                                    format!("{}", r.error.as_deref().unwrap_or("?")),
                                    Tone::Error,
                                );
                            }
                        }
                        (Pending::Handoff, false)
                        | (Pending::Takeover, false)
                        | (Pending::HandoffList, false)
                        | (Pending::HandoffCancel, false)
                        | (Pending::Autorun, false)
                        | (Pending::Flow, false) => {
                            self.push(
                                format!("{}", r.error.as_deref().unwrap_or("?")),
                                Tone::Error,
                            );
                        }
                        (Pending::Recap, false) => {
                            self.btw_id = None;
                            self.btw_title = None;
                            self.busy = false;
                            self.push(
                                tr!(
                                    "摘要出错：{}" | "recap error: {}",
                                    r.error.as_deref().unwrap_or("?")
                                ),
                                Tone::Error,
                            );
                        }
                        (Pending::Btw, false) => {
                            self.btw_id = None;
                            let title = self.btw_title.take();
                            self.busy = false;
                            if title.is_some()
                                && self
                                    .viewer
                                    .as_ref()
                                    .is_some_and(|v| Some(&v.title) == title.as_ref())
                            {
                                self.viewer = None; // close the empty side-question dialog
                            }
                            self.push(
                                tr!(
                                    "临时提问出错：{}" | "btw error: {}",
                                    r.error.as_deref().unwrap_or("?")
                                ),
                                Tone::Error,
                            );
                        }
                        (Pending::ResumeResolve, false) => self.push(
                            tr!(
                                "resume: {} · 当前会话不变"
                                    | "resume: {} · the current session stays",
                                r.error.as_deref().unwrap_or("?")
                            ),
                            Tone::Error,
                        ),
                        (pending, false) => {
                            self.push(
                                format!("error: {}", r.error.as_deref().unwrap_or("?")),
                                Tone::Error,
                            );
                            // Shift+Tab moved the badge before serve answered: put it back
                            if matches!(pending, Pending::Mode | Pending::Plan) {
                                let id = serve.command("status", vec![]);
                                self.pending.push((id, Pending::Status));
                            }
                        }
                    }
                }
            }
            // a model request failed before any output; serve retries it with backoff. One
            // line on screen: the newest attempt replaces the previous one, so a run of
            // retries reads "第 3/3 次重试" instead of a stack of three lines.
            ServeFrame::Retry(rt) => {
                self.last_retry = Some((
                    std::time::Instant::now(),
                    rt.attempt.unwrap_or(0),
                    rt.max.unwrap_or(0),
                ));
                let text = rt.text.unwrap_or_else(|| {
                    format!(
                        "⟳ retry {}/{}: {}",
                        rt.attempt.unwrap_or(0),
                        rt.max.unwrap_or(0),
                        rt.reason.as_deref().unwrap_or("?")
                    )
                });
                self.push_retry(text);
            }
            ServeFrame::Error(e) => {
                let msg = e.message.unwrap_or_else(|| "?".into());
                if e.fatal == Some(true) && msg != "?" {
                    self.fatal_exit = Some(msg.clone());
                }
                self.push(format!("error: {msg}"), Tone::Error);
            }
            // a language server's view of a file tango edited (lsp-diagnostics.ts): the
            // newest list replaces the file's old one; an empty list drops the file
            ServeFrame::Diagnostics(dg) => {
                let file = dg.file.as_deref().unwrap_or("").trim();
                if !file.is_empty() {
                    let mut items: Vec<Problem> = dg
                        .problems
                        .as_array()
                        .map(|a| a.iter().filter_map(Problem::from_json).collect())
                        .unwrap_or_default();
                    items.sort_by_key(|p| (p.severity, p.line, p.col));
                    self.problems.retain(|f| f.file != file);
                    if !items.is_empty() {
                        self.problems.push(FileProblems {
                            file: file.to_string(),
                            items,
                        });
                        self.problems.sort_by(|a, b| a.file.cmp(&b.file));
                    }
                    self.problems_sel = self
                        .problems_sel
                        .min(self.problem_count().saturating_sub(1));
                }
            }
            ServeFrame::CwdMissing(cm) => {
                let cwd = cm.cwd.as_deref().unwrap_or("");
                let msg = tr!(
                    "error: 工作目录不存在：{cwd}。请选择用过的目录，或输入 /路径（也可 /cd <目录>）。"
                        | "error: the working directory does not exist: {cwd}. Pick one you used before, or type /path (/cd <dir> works too)."
                );
                if self.lines.last().map(|l| l.text.as_str()) != Some(msg.as_str()) {
                    self.push(msg, Tone::Error);
                }
                self.open_cwd_picker(&cm.dirs);
            }
            // Live Background Center transitions (started/finished): the cache, the badge,
            // the panel and a one-line ✓/✗ notice update at once, without a prompt. Model
            // reconciliation (`pendingReconcile` / `onComplete`) is a separate channel and
            // never runs here.
            ServeFrame::Background(bg) => self.handle_background_event(&bg),
            ServeFrame::Unknown { .. } => {}
        }
    }

    /// A frame as raw JSON, for tests: the protocol's own model (`tango-client`) reads it, so
    /// a test frame and a real one take exactly the same path.
    #[cfg(test)]
    pub(super) fn frame(&mut self, v: Value, serve: &mut Serve) {
        self.dispatch(v.into(), serve);
    }
}
