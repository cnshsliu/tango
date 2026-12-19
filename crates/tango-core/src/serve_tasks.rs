//! serve.ts: /bg, /subagent, /tasks, stop, worktrees, and the subagent write-back checks.
use super::cmds::arg;
use super::*;

const SUB_SUFFIX: &str =
    "\n\n（你是子代理：在当前目录独立完成这个小任务，最后一句话总结你做了什么。）";

/// What `tango serve -m` should receive. A string (an id or a group name) is passed through,
/// so the child walks the group. An array cannot cross the process boundary, so the child
/// is pinned to the first id.
fn role_model_arg(cwd: &str, value: &Value) -> Option<String> {
    if let Some(s) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_string());
    }
    if value.is_array() {
        let models = crate::config::load_models();
        let groups = crate::project_config::resolve_config(cwd).0["groups"].clone();
        if let Ok(chain) = crate::config::model_chain(value, &models, &groups) {
            return chain
                .first()
                .and_then(|m| m["id"].as_str().map(str::to_string));
        }
    }
    None
}

impl Serve {
    /// Emit on the agent bus and wait for the hook's verdict (bounded: a turn holding the bus on
    /// a permission prompt must not freeze the immediate lane).
    pub(super) fn emit_sync(&self, name: &str, payload: Value) -> Option<Value> {
        let bus = self.bus.lock().unwrap().clone()?;
        let (tx, rx) = mpsc::channel();
        let name = name.to_string();
        std::thread::spawn(move || {
            let mut p = payload;
            let mut b = bus;
            let _ = tx.send(crate::agent::EventSink::emit(&mut b, &name, &mut p));
        });
        rx.recv_timeout(std::time::Duration::from_secs(30))
            .ok()
            .flatten()
    }

    fn start_task(
        &self,
        prompt: &str,
        name: &str,
        role_model: Option<String>,
        parent: Option<String>,
    ) -> Result<Value, String> {
        let cur = self.model()["id"].as_str().unwrap_or("").to_string();
        let cwd = self.cwd();
        let a = crate::bgtask::StartArgs {
            prompt,
            name,
            role_model: role_model.as_deref(),
            main_cwd: &cwd,
            current_model: &cur,
            parent: parent.as_deref(),
        };
        crate::bgtask::start_bg_task(&a, &crate::bgtask::ServeLauncher::default())
    }

    pub(super) fn task_cmds(&self, cmd: &Value, name: &str) -> bool {
        let cwd = self.cwd();
        match name {
            "bg" | "subtask" => {
                let prompt = arg(cmd, "prompt");
                if crate::jsstr::trim(&prompt).is_empty() {
                    self.fail(cmd, format!("{name}: empty prompt"));
                    return true;
                }
                let (ev, at) = if name == "bg" {
                    ("task_created", "bg")
                } else {
                    ("subagent_start", "subtask")
                };
                if let Some(v) = self
                    .emit_sync(ev, json!({"agentType": at, "description": prompt}))
                    .filter(|v| v["block"] == json!(true))
                {
                    self.fail(
                        cmd,
                        format!(
                            "{name} blocked by hook: {}",
                            super::cmds::js_field(&v, "reason")
                        ),
                    );
                    return true;
                }
                let cfg = crate::project_config::resolve_config(&cwd).0;
                let r = if name == "bg" {
                    let k = if cmd["long"] == json!(true) {
                        "longContext"
                    } else {
                        "subagent"
                    };
                    self.start_task(
                        &prompt,
                        &arg(cmd, "name"),
                        role_model_arg(&cwd, &cfg["roles"][k]),
                        None,
                    )
                } else {
                    let me = self.st().id.clone();
                    self.start_task(
                        &format!("{prompt}{SUB_SUFFIX}"),
                        &arg(cmd, "name"),
                        role_model_arg(&cwd, &cfg["roles"]["subagent"]),
                        Some(me),
                    )
                };
                match r {
                    Ok(task) => {
                        let id = task["id"].as_str().unwrap_or("").to_string();
                        if name == "bg" {
                            self.bg_watch
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .push((id, prompt));
                        } else {
                            self.subagent_prompts
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .insert(id, prompt);
                        }
                        // The item's one started frame, real time, the same shape every kind
                        // uses (a restart replays nothing: only a task this serve created
                        // emits one). Its finished counterpart comes from the checks below.
                        let item = crate::background::registry_item(&task);
                        self.out
                            .send(crate::background::background_frame("started", &item));
                        self.ok(cmd, json!({"task": task}));
                    }
                    Err(e) => self.fail(cmd, e),
                }
            }
            "tasks" => match crate::bgtask::reconcile_tasks() {
                Ok(ts) => {
                    let list: Vec<Value> = ts
                        .iter()
                        .map(|t| {
                            let p = t["prompt"].as_str().unwrap_or("");
                            let prompt = if crate::jsstr::len16(p) > 60 {
                                crate::jsstr::take16(p, 60) + "…"
                            } else {
                                p.to_string()
                            };
                            let mut o = serde_json::Map::new();
                            for k in ["id", "name", "status", "model"] {
                                if let Some(v) = t.get(k) {
                                    o.insert(k.into(), v.clone());
                                }
                            }
                            o.insert("prompt".into(), json!(prompt));
                            for k in ["worktree", "sessionId", "startedAt", "endedAt"] {
                                if let Some(v) = t.get(k) {
                                    o.insert(k.into(), v.clone());
                                }
                            }
                            Value::Object(o)
                        })
                        .collect();
                    self.ok(cmd, json!({"tasks": list}));
                }
                Err(e) => self.fail(cmd, e),
            },
            "stop_task" => {
                let id = if cmd["task"].is_null() {
                    super::cmds::js_str(&cmd["id"])
                } else {
                    super::cmds::js_str(&cmd["task"])
                };
                match crate::bgtask::stop_task(&id) {
                    Ok(t) => self.ok(cmd, json!({"task": {"id": t["id"], "status": t["status"]}})),
                    Err(e) => self.fail(cmd, e),
                }
            }
            "worktree_create" => {
                let base = cmd["base"]
                    .as_str()
                    .filter(|b| !b.is_empty())
                    .map(String::from);
                match crate::worktrees::worktree_create(&cwd, &arg(cmd, "name"), base.as_deref()) {
                    Ok(e) => self.ok(cmd, e),
                    Err(e) => self.fail(cmd, e),
                }
            }
            "worktree_list" => {
                self.ok(cmd, json!({"worktrees": crate::worktrees::worktree_list()}))
            }
            "worktree_remove" => match crate::worktrees::worktree_remove(
                &cwd,
                &arg(cmd, "name"),
                cmd["force"] == json!(true),
            ) {
                Ok(()) => {
                    let mut d = json!({});
                    if let Some(n) = cmd.get("name") {
                        d["removed"] = n.clone();
                    }
                    self.ok(cmd, d)
                }
                Err(e) => self.fail(cmd, e),
            },
            "worktree_merge" => match crate::worktrees::worktree_merge(&cwd, &arg(cmd, "name")) {
                Ok((merged, output)) => self.ok(cmd, json!({"merged": merged, "output": output})),
                Err(e) => self.fail(cmd, e),
            },
            _ => return false,
        }
        true
    }
}

impl Serve {
    /// /bg tasks this serve started: TaskCompleted fires once each one stops running.
    /// A finished shell background process is announced to the UI at once (the 2s idle poll),
    /// not only on the next prompt: the user sees ✓/✗ without typing anything.
    ///
    /// This is the NOTICE fallback only — the human-readable chat line. The typed `background`
    /// finished frame is emitted by the process book's own `on_finish` listener exactly once
    /// per live exit (registered at serve start), so the two channels never double-emit.
    fn announce_finished_processes(&self) {
        let procs = crate::processes::list_processes();
        let mut seen = self.seen_bg_procs.lock().unwrap_or_else(|p| p.into_inner());
        for p in crate::processes::newly_finished(&mut seen, &procs) {
            let state = if let Some(sig) = &p.signal {
                format!("killed ({sig})")
            } else {
                format!(
                    "exit {}",
                    p.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "null".into())
                )
            };
            let ok = p.exit_code == Some(0) && p.signal.is_none();
            let mark = if ok { "✓" } else { "✗" };
            let text = self.ui(
                &format!("{mark} 后台 {} 完成（{state}）· process_logs {} 查看输出", p.id, p.id),
                &format!("{mark} background {} finished ({state}) · process_logs {} for output", p.id, p.id),
            );
            self.out.send(json!({"type": "notice", "text": text}));
        }
    }

    /// Allow-once invariant: the caller holds `checking_subtasks` (the serialization guard in
    /// `check_subtasks`), so only one thread runs this at a time. Without the guard, the 2s
    /// idle poll and a `check_subtasks_later` thread could both observe a finished watched
    /// task and both emit its finished frame + `task_completed` hook.
    fn check_bg_tasks(&self) {
        if self.bg_watch.lock().unwrap_or_else(|p| p.into_inner()).is_empty() {
            return;
        }
        let Ok(tasks) = crate::bgtask::reconcile_tasks() else {
            return;
        };
        let watch = self.bg_watch.lock().unwrap_or_else(|p| p.into_inner()).clone();
        for (id, prompt) in watch {
            let t = tasks.iter().find(|x| x["id"] == id.as_str());
            if t.map(|t| t["status"] == "running").unwrap_or(false) {
                continue;
            }
            self.bg_watch
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain(|w| w.0 != id);
            let status = t
                .and_then(|t| t["status"].as_str())
                .unwrap_or("failed")
                .to_string();
            // The watched task's one finished frame — the watch list holds only ids this serve
            // created, and the entry is removed below, so this fires exactly once per task and
            // never replays for tasks of a previous serve.
            if let Some(t) = t {
                let item = crate::background::registry_item(t);
                self.background.note_finished_unread(&item.uid);
                self.out
                    .send(crate::background::background_frame("finished", &item));
            }
            self.emit_sync("task_completed", json!({"agentType": "bg", "description": prompt, "taskId": id, "success": status == "done", "status": status}));
        }
    }

    /// A finished subagent is seen (SubagentStop) once; idle, its summary is written into the
    /// session and shown; mid-turn it is shown at once and written when the turn ends.
    pub(super) fn check_subtasks(&self) {
        // Take the guard BEFORE touching the shared bg-watch/process state: only the guard
        // holder may run announce_finished_processes/check_bg_tasks, otherwise two concurrent
        // callers both emit the bg finished frame and the task_completed hook.
        if self.checking_subtasks.swap(true, Ordering::SeqCst) {
            return;
        }
        self.announce_finished_processes();
        self.check_bg_tasks();
        let me = self.st().id.clone();
        for t in crate::bgtask::reconcile_tasks().unwrap_or_default() {
            if t["parent"] != me.as_str()
                || t["reported"] == json!(true)
                || t["status"] == "running"
            {
                continue;
            }
            let id = t["id"].as_str().unwrap_or("").to_string();
            let known = self
                .seen_subtasks
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&id)
                .cloned();
            let mut s = known.unwrap_or_else(|| self.see_subtask(&t));
            if self.flow.lock().unwrap().in_flight {
                if !s.2 {
                    self.notify_subtask(&t, &mut s, true);
                    self.seen_subtasks
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(id, s);
                }
                continue;
            }
            // Exactly-once: the finished frame is emitted by `see_subtask`, which runs only
            // while the id is absent from `seen_subtasks`. Keep the entry unless the registry
            // write succeeds, so a failed write retries on the next poll without re-emitting
            // the frame (and the message/notice) for the same subagent.
            if crate::bgtask::update_task(&id, &json!({"reported": true})).is_ok() {
                self.seen_subtasks
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
                if let Some(sum) = &s.1 {
                    let _ = self.st().append_message(json!({"role": "assistant", "content": [{"type": "text", "text": format!("⑂ subagent {} 完成：{sum}", s.0)}]}), None);
                }
                if !s.2 {
                    self.notify_subtask(&t, &mut s, false);
                }
            }
        }
        self.checking_subtasks.store(false, Ordering::SeqCst);
    }

    fn see_subtask(&self, t: &Value) -> (String, Option<String>, bool) {
        let id = t["id"].as_str().unwrap_or("").to_string();
        // This subagent's one finished frame: see_subtask runs at most once per id per serve
        // (the registry's `reported` flag and the parent==me check keep a restart from
        // replaying old history), so the frame fires exactly once, at the first live
        // observation of the finished subagent of this serve.
        let item = crate::background::registry_item(t);
        self.background.note_finished_unread(&item.uid);
        self.out
            .send(crate::background::background_frame("finished", &item));
        let name = t["name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .or(t["worktreeName"].as_str())
            .unwrap_or("")
            .to_string();
        let prompt = self
            .subagent_prompts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&id)
            .unwrap_or_else(|| {
                t["prompt"]
                    .as_str()
                    .unwrap_or("")
                    .split("\n\n（你是子代理")
                    .next()
                    .unwrap_or("")
                    .to_string()
            });
        let mut summary = None;
        if t["status"] == "done" {
            if let Some(sub) = t["sessionId"]
                .as_str()
                .and_then(|sid| SessionStore::open(&sessions_dir(), sid).ok())
            {
                let msgs = sub.all_messages();
                let last = msgs.iter().rev().find(|m| {
                    m["role"] == "assistant"
                        && m["content"]
                            .as_array()
                            .map(|a| a.iter().any(|b| b["type"] == "text"))
                            .unwrap_or(false)
                });
                let text: String = last
                    .and_then(|m| m["content"].as_array())
                    .map(|a| {
                        a.iter()
                            .filter(|b| b["type"] == "text")
                            .map(|b| b["text"].as_str().unwrap_or(""))
                            .collect()
                    })
                    .unwrap_or_default();
                let lines: Vec<&str> = crate::jsstr::trim(&text)
                    .split('\n')
                    .filter(|l| !l.is_empty())
                    .collect();
                summary = Some(crate::jsstr::take16(
                    &lines[lines.len().saturating_sub(6)..].join(" "),
                    500,
                ));
            }
        }
        let s = (name, summary, false);
        self.seen_subtasks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.clone(), s.clone());
        self.emit_sync("subagent_stop", json!({"agentType": "subtask", "description": prompt, "taskId": id, "success": t["status"] == "done", "status": t["status"]}));
        s
    }

    fn notify_subtask(&self, t: &Value, s: &mut (String, Option<String>, bool), later: bool) {
        s.2 = true;
        let sid = super::cmds::js_field(t, "sessionId");
        let text = match &s.1 {
            Some(sum) => {
                let tail = if later {
                    self.ui(
                        " · 本回合结束后写入会话",
                        " · written to the session after this turn",
                    )
                } else {
                    String::new()
                };
                let (zs, es) = if sum.is_empty() {
                    ("（没有文字回复）", "(no text reply)")
                } else {
                    (sum.as_str(), sum.as_str())
                };
                self.ui(
                    &format!(
                        "⑂ subagent {} 完成：{zs}（/resume {sid} 看全程{tail}）",
                        s.0
                    ),
                    &format!(
                        "⑂ subagent {} done: {es} (/resume {sid} for the full run{tail})",
                        s.0
                    ),
                )
            }
            None => {
                let f = t["status"] == "failed";
                self.ui(
                    &format!("⑂ subagent {} {}", s.0, if f { "失败" } else { "停止" }),
                    &format!(
                        "⑂ subagent {} {}",
                        s.0,
                        if f { "failed" } else { "stopped" }
                    ),
                )
            }
        };
        self.notice(text);
    }
}
