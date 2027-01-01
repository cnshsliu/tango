//! serve.ts: agents/roles, MCP + plugins, hygiene switches, autorun, skills, memory, init, prompt presets.
use super::cmds::{arg, js_field};
use super::*;

impl Serve {
    pub(super) fn more_cmds(&self, cmd: &Value, name: &str) -> bool {
        match name {
            "agents_show" => {
                let c = crate::project_config::resolve_config(&self.cwd()).0;
                let custom = c["subAgents"].as_array().cloned().unwrap_or_default();
                let subs: Vec<Value> = crate::task::all_sub_agents(&custom).into_iter().map(|d| json!({"name": d.name, "readonly": d.readonly, "model": d.model.unwrap_or_default(), "description": d.description.unwrap_or_default()})).collect();
                self.ok(cmd, json!({"roles": if c["roles"].is_null() { json!({}) } else { c["roles"].clone() }, "groups": if c["groups"].is_null() { json!({}) } else { c["groups"].clone() }, "driver": self.model()["id"], "subAgents": subs}));
            }
            "agents_set" => {
                let (role, model_id) = (arg(cmd, "role"), arg(cmd, "model"));
                if !["driver", "subagent", "longContext", "plan"].contains(&role.as_str()) {
                    self.fail(
                        cmd,
                        "agents_set: role must be driver | subagent | longContext | plan",
                    );
                    return true;
                }
                let models = crate::config::load_models();
                let groups = crate::project_config::resolve_config(&self.cwd()).0["groups"].clone();
                let chain = match crate::config::model_chain(&json!(model_id), &models, &groups) {
                    Ok(c) => c,
                    Err(e) => {
                        self.fail(cmd, format!("agents_set: {e}"));
                        return true;
                    }
                };
                let found = chain[0].clone();
                let mut roles = Value::Null;
                let _ = crate::config::update_config(|m| {
                    let mut r = m
                        .get("roles")
                        .and_then(|v| v.as_object())
                        .cloned()
                        .unwrap_or_default();
                    r.insert(role.clone(), json!(model_id));
                    roles = Value::Object(r.clone());
                    m.insert("roles".into(), Value::Object(r));
                });
                if role == "driver" {
                    {
                        let skipped = {
                            let mut live = self.live.lock().unwrap();
                            live.model = found;
                            live.chain = chain;
                            live.group = crate::config::session_group(
                                &json!({"groups": groups, "model": model_id}),
                                Some(&model_id),
                            );
                            live.skipped.clone()
                        };
                        skipped.lock().unwrap().clear();
                    }
                    let _ = self.st().set_model(self.model()["id"].as_str().unwrap_or(""));
                }
                self.ok(cmd, json!({"roles": roles}));
            }
            "mcp_add" => {
                let id = crate::jsstr::trim(&arg(cmd, "name")).to_lowercase();
                let cat = crate::misc::mcp_catalog();
                let list = cat.as_array().unwrap();
                let Some(entry) = list.iter().find(|c| {
                    c["id"] == id.as_str()
                        || c["name"].as_str().map(|n| n.to_lowercase()) == Some(id.clone())
                }) else {
                    let ids: Vec<&str> = list.iter().filter_map(|c| c["id"].as_str()).collect();
                    self.fail(
                        cmd,
                        format!("mcp_add: not in the catalog ({})", ids.join(", ")),
                    );
                    return true;
                };
                let eid = entry["id"].as_str().unwrap_or("").to_string();
                if crate::config::load_config()["mcpServers"]
                    .get(&eid)
                    .is_some()
                {
                    self.fail(cmd, format!("mcp \"{eid}\" is already configured"));
                    return true;
                }
                let spec = entry["spec"].clone();
                let _ = crate::config::update_config(|m| {
                    let mut s = m
                        .get("mcpServers")
                        .and_then(|v| v.as_object())
                        .cloned()
                        .unwrap_or_default();
                    s.insert(eid.clone(), spec);
                    m.insert("mcpServers".into(), Value::Object(s));
                });
                self.ok(cmd, json!({"added": eid, "auth": entry["auth"]}));
            }
            "plugins_list" => self.ok(
                cmd,
                json!({"plugins": crate::host::load_plugin_hooks().list}),
            ),
            "mcp_list" => {
                let cfg = self.config.lock().unwrap().clone();
                let servers: Vec<Value> = self
                    .mcp_names
                    .iter()
                    .map(|n| {
                        let s = crate::mcp::server(n, cfg["mcpServers"][n].clone());
                        let mut o =
                            json!({"name": n, "connected": s.connected(), "target": s.target()});
                        if let Some(e) = s
                            .last_error
                            .lock()
                            .unwrap()
                            .clone()
                            .filter(|e| !e.is_empty())
                        {
                            o["error"] = json!(e);
                        }
                        o
                    })
                    .collect();
                self.ok(
                    cmd,
                    json!({"servers": servers, "catalog": crate::misc::mcp_catalog()}),
                );
            }
            "hygiene_set" => self.hygiene_set(cmd),
            "hygiene_close_all" => self.hygiene_close_all(cmd),
            "hygiene_open_all" => self.hygiene_open_all(cmd),
            "hygiene_days" => self.hygiene_set_days(cmd),
            "flow" => {
                let want = crate::jsstr::trim(&arg(cmd, "on")).to_string();
                if !want.is_empty() {
                    let Some(level) = crate::session::FlowLevel::parse(&want) else {
                        self.fail(cmd, "flow: on, off, auto, auto effort or auto model");
                        return true;
                    };
                    if let Err(e) = self.st().set_flow_level(level) {
                        self.fail(cmd, e.to_string());
                        return true;
                    }
                    self.live.lock().unwrap().flow = level;
                }
                let level = self.live.lock().unwrap().flow;
                self.ok(cmd, json!({"on":level.enabled(), "level":level.name()}));
            }
            "discuss" => {
                let want = crate::jsstr::trim(&arg(cmd, "on")).to_string();
                match want.as_str() {
                    // a bare query reports what is in force and changes nothing
                    "" => {
                        let (on, before) = {
                            let l = self.live.lock().unwrap();
                            (l.discuss, l.discuss_before.clone())
                        };
                        self.ok(
                            cmd,
                            json!({"on": on, "mode": self.perm.lock().unwrap().mode, "modeBefore": before}),
                        );
                    }
                    // `text` is what the person typed after /discuss: its first word may name
                    // the model to talk with. The route is resolved here, before the
                    // discussion is accepted, and the reply hands back the topic to submit —
                    // with the selector taken out, so the model never sees its own name as a
                    // request. A client that sends only `on` still works: the configured
                    // default applies and there is no topic to send.
                    "on" | "true" => {
                        let raw = cmd["text"].as_str().map(str::to_string);
                        let explicit = crate::jsstr::trim(&arg(cmd, "model")).to_string();
                        let (parsed, topic) = match &raw {
                            Some(t) => {
                                let (sel, rest) = self.discuss_split(t);
                                (sel, Some(rest))
                            }
                            None => (None, None),
                        };
                        let sel = crate::serve::discuss_pick_sel(
                            parsed,
                            (!explicit.is_empty()).then_some(explicit),
                            self.discuss_default_sel(),
                        );
                        if let Some(name) = sel.as_deref().filter(|name| {
                            crate::config::SUGGESTED_GROUPS.contains(name)
                                && !self.effective().0["groups"].get(*name).is_some_and(Value::is_array)
                        }) {
                            let zh = self.ui("zh", "en") == "zh";
                            let ids: Vec<String> = crate::config::load_models()
                                .iter()
                                .filter(|m| crate::config::has_key(m))
                                .filter_map(|m| m["id"].as_str().map(String::from))
                                .collect();
                            self.reply(cmd, false, Some(json!({"help": crate::config::group_help(name, &ids, zh)})), Some(crate::config::group_missing_short(name, zh)));
                            return true;
                        }
                        match self.begin_discuss(sel.as_deref()) {
                            Ok(mut v) => {
                                if let Some(t) = topic {
                                    v["topic"] = json!(t);
                                }
                                self.ok(cmd, v);
                            }
                            Err(e) => self.fail(cmd, e),
                        }
                    }
                    "off" | "false" => match self.end_discuss() {
                        Ok(v) => self.ok(cmd, v),
                        Err(e) => self.fail(cmd, e),
                    },
                    _ => {
                        self.fail(cmd, "discuss: on or off");
                        return true;
                    }
                }
            }
            "autorun" => {
                let want = crate::jsstr::trim(&arg(cmd, "policy")).to_string();
                let mut a = self.autorun.lock().unwrap();
                if ["auto", "ask", "off"].contains(&want.as_str()) {
                    a.policy = want;
                }
                let last_hour = a.runs_last_hour();
                self.ok(cmd, json!({"policy": a.policy, "maxDepth": jsnum(a.max_depth), "perHour": jsnum(a.per_hour), "runsLastHour": last_hour, "queued": a.queue.len()}));
            }
            _ => return self.more_cmds2(cmd, name),
        }
        true
    }
}

/// /autorun state: wake requests from other sessions may auto-start a turn (bounded).
pub struct AutoRun {
    pub policy: String,
    pub max_depth: f64,
    pub per_hour: f64,
    pub runs_at: Vec<u64>,
    pub queue: Vec<(String, String, u64)>,
    /// the auto-started turn running now: (from, depth, last assistant text)
    pub turn: Option<(String, u64, String)>,
}

impl AutoRun {
    pub fn from_config(cfg: &Value) -> Self {
        let p = cfg["autoRun"]
            .as_str()
            .filter(|p| *p == "ask" || *p == "off")
            .unwrap_or("auto");
        AutoRun {
            policy: p.into(),
            max_depth: cfg["autoRunMaxDepth"].as_f64().unwrap_or(2.0),
            per_hour: cfg["autoRunPerHour"].as_f64().unwrap_or(6.0),
            runs_at: vec![],
            queue: vec![],
            turn: None,
        }
    }
    fn runs_last_hour(&mut self) -> usize {
        let cut = now_ms().saturating_sub(3_600_000);
        self.runs_at.retain(|t| *t >= cut);
        self.runs_at.len()
    }
}

impl Serve {
    /// Wake requests merged from handoffs/mail: queue the ones the policy and caps allow.
    pub(super) fn maybe_auto_run(&self, items: Vec<(String, String, bool, u64)>) {
        for (from, text, wake, depth) in items {
            let (policy, maxd, perh, last) = {
                let mut a = self.autorun.lock().unwrap();
                let l = a.runs_last_hour();
                (a.policy.clone(), a.max_depth, a.per_hour, l)
            };
            if !wake || policy == "off" {
                continue;
            }
            let sf = short_id(&from);
            if depth as f64 >= maxd {
                self.notice(self.ui(
                    &format!(
                        "⚡ 来自会话 {sf} 的开工请求到深度上限（{}），只并入不开跑",
                        jsnum(maxd)
                    ),
                    &format!(
                        "⚡ Wake from session {sf} hit the depth cap ({}); merged, not started",
                        jsnum(maxd)
                    ),
                ));
                continue;
            }
            if last as f64 >= perh {
                self.notice(self.ui(
                    &format!("⚡ 自动开工达到每小时上限（{}），只并入不开跑", jsnum(perh)),
                    &format!(
                        "⚡ Auto-start hit the hourly cap ({}); merged, not started",
                        jsnum(perh)
                    ),
                ));
                continue;
            }
            if policy == "ask" {
                let ask = self.perm.lock().unwrap().ask.clone();
                let call = json!({"type": "tool_call", "id": "autorun", "name": "autorun", "input": {"from": sf, "text": crate::jsstr::take16(&text, 400)}});
                let reason = self.ui(
                    &format!("会话 {sf} 请求你自动开工"),
                    &format!("Session {sf} asks you to auto-start"),
                );
                if !ask.map(|f| f(&call, &reason)).unwrap_or(false) {
                    continue;
                }
            }
            self.autorun.lock().unwrap().queue.push((from, text, depth));
        }
        self.pump_auto();
    }

    /// Start the next queued wake when idle (no turn, no auto turn).
    pub(super) fn pump_auto(&self) {
        let job = {
            let in_flight = self.flow.lock().unwrap().in_flight;
            let mut a = self.autorun.lock().unwrap();
            if in_flight || a.turn.is_some() || a.queue.is_empty() {
                return;
            }
            let (from, text, depth) = a.queue.remove(0);
            a.turn = Some((from.clone(), depth, String::new()));
            a.runs_at.push(now_ms());
            (from, text, depth, a.policy.clone())
        };
        let sf = short_id(&job.0);
        self.notice(self.ui(
            &format!(
                "⚡ 自动开工（来自会话 {sf} · 深度 {} · 授权 {}）",
                job.2, job.3
            ),
            &format!(
                "⚡ Auto-start (from session {sf} · depth {} · policy {})",
                job.2, job.3
            ),
        ));
        self.enqueue_prompt(json!({"cmd": "prompt", "text": job.1, "auto": true}));
    }

    pub(super) fn auto_feedback(&self, a: &(String, u64, String)) {
        let next = a.1 + 1;
        let body = crate::jsstr::take16(crate::jsstr::trim(&a.2), 1500);
        let body = if body.is_empty() {
            "(no text output)".to_string()
        } else {
            body
        };
        let me = self.st().id.clone();
        let max = self.autorun.lock().unwrap().max_depth;
        let _ = crate::collab::send_mail(
            &a.0,
            &me,
            &format!(
                "⚡ auto-feedback · session {} ran your request automatically; result:\n{body}",
                short_id(&me)
            ),
            Some((next as f64) < max),
            Some(next as u32),
        );
        let sf = short_id(&a.0);
        self.notice(self.ui(
            &format!("⚡ 自动反馈已发回会话 {sf}（深度 {next}）"),
            &format!("⚡ Auto-feedback sent back to session {sf} (depth {next})"),
        ));
    }
}

impl Serve {
    /// A synthetic prompt through the serial queue (goal, loop, autorun): handled like a queued
    /// command, never interrupted-dropped.
    pub(super) fn enqueue_prompt(&self, cmd: Value) {
        let tx = self.jobs.lock().unwrap().clone();
        let me = self.me.lock().unwrap().upgrade();
        if let (Some(tx), Some(me)) = (tx, me) {
            me.dispatch(cmd, &tx);
        }
    }

    /// /goal auto-continuation: ask (no tools) whether the goal is done, blocked or stalled;
    /// continue, pause or clear.
    pub(super) fn maybe_continue_goal(&self, agent: &mut A) {
        let (text, paused, rounds, max, gen, sup) = {
            let g = self.goal.lock().unwrap();
            (
                g.text.clone(),
                g.paused,
                g.rounds,
                g.max_rounds,
                g.gen,
                g.supervisor.clone(),
            )
        };
        let Some(text) = text.filter(|_| !paused) else {
            return;
        };
        // an interrupted turn does not auto-continue: the user stopped this round on purpose.
        // The flag stays set until the worker finishes the job; checking it here skips the
        // done-check request (ask() would return "aborted" at once anyway)
        if self.abort.load(Ordering::SeqCst) {
            return;
        }
        // pause / interrupt / an unanswered `?choice` or budget decision / exhausted blocked
        // state all stop automatic progress until the user acts.
        if sup.interrupted || sup.awaiting_user.is_some() || sup.blocked_reason.is_some() {
            return;
        }
        // Do not run the done-check while supervised background work is running or failed: a
        // model YES cannot clear an outstanding failure, and a failure is handled through the
        // bounded supervisor recovery path instead of spawning duplicate continuation turns.
        // A failed verdict is resolved by a new verdict, not by a shell job.
        if sup.has_active() || sup.failed.iter().any(|uid| uid != "goal:check") {
            return;
        }
        // This clean turn is now responsible for the goal wake: clear a deferred resume flag so
        // the idle tick does not enqueue a second check afterward.
        {
            let mut g = self.goal.lock().unwrap();
            if g.gen == gen && g.text.as_deref() == Some(text.as_str()) && !g.paused
                && !g.supervisor.has_active() && !g.supervisor.has_failed()
                && g.supervisor.needs_resume
            {
                g.supervisor.clear_needs_resume();
                drop(g);
                self.persist_goal();
            }
        }
        if max > 0 && rounds >= max {
            {
                let mut g = self.goal.lock().unwrap();
                if g.gen != gen || g.text.as_deref() != Some(text.as_str()) || g.paused {
                    return;
                }
                g.paused = true;
            }
            self.persist_goal();
            self.notice(self.ui(&format!("目标连续 {max} 轮未达成，自动继续已暂停（/goal resume 继续，/goal max N 调整上限，0 为不限）"), &format!("Goal not met after {max} rounds; auto-continue paused (/goal resume to carry on, /goal max N to adjust, 0 = unlimited)")));
            return;
        }
        // On the session model on purpose, unlike the flow decision: this verdict rides the whole
        // context to judge work the session model itself claims is finished. A wrong YES stops the
        // autopilot, a wrong NO spends another full round — so one short call saved here is priced
        // against a whole round, and it happens once per round, not once per turn. The verdict is
        // four-way: the model has seen the whole history, so it can also say the goal is blocked
        // on something external or that the last rounds only repeated themselves — both pause
        // instead of spending another round on it.
        let check = match agent.ask_quiet(&format!(
            "目标是否已达成？目标：{text}\n选一个词回答（只回答该词）：YES＝已达成；BLOCKED＝剩余项全部被外部条件阻塞（授权、凭证、缺真实数据或等人工输入），没有任何可执行的工具步骤能推进它们；STALLED＝还有剩余项，但最近几轮只在重复同样的只读检查、或换措辞重述同一个结论，没有实际新进展；NO＝还有可推进的步骤。"
        )) {
            Ok(c) => c,
            Err(_) => {
                // a failed done-check uses the same bounded recovery instead of silently
                // returning and stalling the goal
                let applied = {
                    let mut g = self.goal.lock().unwrap();
                    if g.gen == gen
                        && g.text.as_deref() == Some(text.as_str())
                        && !g.paused
                        && !g.supervisor.interrupted
                        && g.supervisor.awaiting_user.is_none()
                    {
                        g.supervisor.note_synthetic_failure("goal:check", now_ms());
                        true
                    } else {
                        false
                    }
                };
                if applied {
                    self.persist_goal();
                }
                return;
            }
        };
        let ans: String = check["content"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|b| b["type"] == "text")
                    .map(|b| b["text"].as_str().unwrap_or(""))
                    .collect()
            })
            .unwrap_or_default();
        // Recheck the generation and goal state after the awaited check: /goal off, pause, new
        // goal, interrupt, or an awaiting-user gate landed while it was in flight.
        {
            let g = self.goal.lock().unwrap();
            if g.gen != gen
                || g.text.as_deref() != Some(text.as_str())
                || g.paused
                || g.supervisor.interrupted
                || g.supervisor.awaiting_user.is_some()
                || check["stopReason"] == "aborted"
            {
                return;
            }
        }
        if crate::jsstr::trim(&ans).is_empty() {
            let applied = {
                let mut g = self.goal.lock().unwrap();
                if g.gen == gen && g.text.as_deref() == Some(text.as_str()) && !g.paused {
                    g.supervisor.note_synthetic_failure("goal:check", now_ms());
                    true
                } else {
                    false
                }
            };
            if applied {
                self.persist_goal();
            }
            return;
        }
        // A valid done-check response recovers a previous harness check failure; real
        // background failures are never cleared here.
        {
            let mut g = self.goal.lock().unwrap();
            if g.gen == gen
                && g.text.as_deref() == Some(text.as_str())
                && g.supervisor.failed.contains("goal:check")
            {
                g.supervisor.clear_synthetic("goal:check");
                drop(g);
                self.persist_goal();
            }
        }
        {
            let g = self.goal.lock().unwrap();
            if g.gen != gen
                || g.text.as_deref() != Some(text.as_str())
                || g.paused
                || g.supervisor.has_active()
                || g.supervisor.has_failed()
            {
                return;
            }
        }
        // blocked / stalled: keep the goal, pause it, tell the person once — the next round
        // would only repeat the same blocked report (or the same read-only lookups)
        let (blocked, stalled) = (
            crate::misc::goal_blocked(&ans),
            crate::misc::goal_stalled(&ans),
        );
        if blocked || stalled {
            {
                let mut g = self.goal.lock().unwrap();
                if g.gen != gen || g.text.as_deref() != Some(text.as_str()) || g.paused {
                    return;
                }
                g.paused = true;
            }
            self.persist_goal();
            let notice = if blocked {
                self.ui(
                    &format!("⏸ goal 已暂停：剩余项被外部条件阻塞，没有可执行步骤（{text}）· /goal resume 恢复，/goal off 清除"),
                    &format!("⏸ Goal paused: the rest waits on external conditions, nothing executable is left ({text}) · /goal resume, /goal off"),
                )
            } else {
                self.ui(
                    &format!("⏸ goal 已暂停：连续几轮没有新进展（{text}）· /goal resume 恢复，/goal off 清除"),
                    &format!("⏸ Goal paused: the last rounds made no new progress ({text}) · /goal resume, /goal off"),
                )
            };
            self.notice(notice);
            return;
        }
        if crate::misc::goal_achieved(&ans) {
            // Completion requires both the model verdict and supervisor evidence that no
            // active/failed work remains and the goal generation did not move on.
            let Some(resources) = self.finish_goal_completed(gen) else {
                return;
            };
            self.goal_cleared_notice(self.ui(
                &format!("✓ 目标完成：{text}"),
                &format!("✓ Goal done: {text}"),
            ));
            self.release_goal_temporary_resources(&resources);
            return;
        }
        let r = {
            let mut g = self.goal.lock().unwrap();
            if g.gen != gen || g.text.as_deref() != Some(text.as_str()) || g.paused {
                return;
            }
            g.rounds += 1;
            g.rounds
        };
        self.persist_goal();
        self.notice(self.ui(
            &format!("● goal 自动继续（第 {r}/{max} 轮）：{text}"),
            &format!("● goal auto-continue (round {r}/{max}): {text}"),
        ));
        // the round rides the gen it was enqueued with: /goal off (or pause, a new goal)
        // before it starts retires it at the head of the queue
        self.enqueue_prompt(json!({"cmd": "prompt", "text": crate::misc::goal_prompt(&text), "goalGen": gen}));
    }
}

impl Serve {
    fn more_cmds2(&self, cmd: &Value, name: &str) -> bool {
        match name {
            "skills" => {
                let td = crate::paths::tango_dir().to_string_lossy().into_owned();
                let skills: Vec<Value> = crate::context::discover_skills(&self.cwd(), false).into_iter().map(|k| {
                    let scope = if k.path.starts_with(&td) { "global" } else { "project" };
                    json!({"name": k.name, "description": k.description, "path": k.path, "scope": scope})
                }).collect();
                self.ok(cmd, json!({"skills": skills}));
            }
            "memory" => {
                let path = crate::paths::tango_dir().join("AGENTS.md");
                self.ok(cmd, json!({"text": std::fs::read_to_string(&path).unwrap_or_default(), "path": path.to_string_lossy()}));
            }
            "remember" => {
                let line = crate::jsstr::trim(&arg(cmd, "text")).to_string();
                if line.is_empty() {
                    self.fail(cmd, "remember: empty text");
                    return true;
                }
                let path = crate::paths::tango_dir().join("AGENTS.md");
                let _ = std::fs::create_dir_all(crate::paths::tango_dir());
                let prefix = match std::fs::read_to_string(&path) {
                    Ok(prev) => {
                        if !prev.contains("# Tango memory") && !prev.ends_with('\n') {
                            "\n"
                        } else {
                            ""
                        }
                    }
                    Err(_) => {
                        let _ = std::fs::write(&path, "# Tango memory\n\n");
                        ""
                    }
                };
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(&path)
                {
                    let _ = write!(f, "{prefix}- {line}\n");
                }
                self.ok(
                    cmd,
                    json!({"remembered": line, "path": path.to_string_lossy()}),
                );
            }
            "init" => self.init(cmd),
            "preset_save" | "preset_list" | "preset_get" => self.presets(cmd, name),
            "someday" => self.someday(cmd),
            "login" | "logout" => {
                // the browser flow takes minutes: it runs beside the queue, reporting by notice
                let me = self.me.lock().unwrap().upgrade();
                if let Some(sv) = me {
                    let (out, provider, c) = (
                        name == "logout",
                        arg(cmd, "provider").trim().to_string(),
                        cmd.clone(),
                    );
                    std::thread::spawn(move || sv.login_flow(out, provider, c));
                }
            }
            _ => return false,
        }
        true
    }

    fn init(&self, cmd: &Value) {
        let cwd = self.cwd();
        let agents = std::path::Path::new(&cwd).join("AGENTS.md");
        if agents.exists() && cmd["force"] != json!(true) {
            return self.fail(
                cmd,
                "AGENTS.md already exists — /init --force to append a tango section",
            );
        }
        let markers = [
            ("package.json", "Node/TypeScript (npm)"),
            ("Cargo.toml", "Rust (cargo)"),
            ("pyproject.toml", "Python (uv/pip)"),
            ("go.mod", "Go"),
            ("pom.xml", "Java (Maven)"),
            ("requirements.txt", "Python (pip)"),
        ];
        let mut found: Vec<&str> = Vec::new();
        let mut pkg = String::new();
        for (file, label) in markers {
            let p = std::path::Path::new(&cwd).join(file);
            if std::fs::read(&p).is_ok() {
                found.push(label);
                if file == "package.json" {
                    pkg = std::fs::read_to_string(&p)
                        .ok()
                        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                        .and_then(|v| v["name"].as_str().map(String::from))
                        .unwrap_or_default();
                }
            }
        }
        let mut tree: Vec<String> = Vec::new();
        fn walk(dir: &std::path::Path, depth: usize, tree: &mut Vec<String>) {
            if depth > 2 || tree.len() > 40 {
                return;
            }
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            let mut es: Vec<String> = rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|e| !e.starts_with('.') && e != "node_modules" && e != "target")
                .collect();
            es.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            for e in es.into_iter().take(20) {
                tree.push(format!("{}- {e}", "  ".repeat(depth)));
                walk(&dir.join(&e), depth + 1, tree);
            }
        }
        walk(std::path::Path::new(&cwd), 0, &mut tree);
        let title = if pkg.is_empty() {
            String::new()
        } else {
            format!(" — {pkg}")
        };
        let t = if tree.is_empty() {
            "（空目录）".to_string()
        } else {
            tree.join("\n")
        };
        let f = if found.is_empty() {
            "- 未识别（手工补充）".to_string()
        } else {
            found
                .iter()
                .map(|f| format!("- {f}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let body = format!("# AGENTS.md{title}\n\n> 由 /init 生成 — 请按项目实际情况补全。tango 每次请求自动读取本文件。\n\n## 项目结构\n\n{t}\n\n## 工具链\n\n{f}\n\n## 约定\n\n- （构建/测试命令，例如 npm test）\n- （代码风格、目录约定）\n- （禁区：不要改的文件/目录）\n");
        let out = if cmd["force"] == json!(true) {
            format!(
                "{}\n{body}",
                std::fs::read_to_string(&agents).unwrap_or_default()
            )
        } else {
            body
        };
        let _ = std::fs::write(&agents, out);
        self.ok(cmd, json!({"path": agents.to_string_lossy()}));
    }
}

/// Prompt templates. An old `presets.json` that is a name→text object is moved once,
/// so the name is no longer shared with the model preset files.
fn template_file() -> std::path::PathBuf {
    let dir = crate::paths::tango_dir();
    let now = dir.join("templates.json");
    if !now.exists() {
        let old = dir.join("presets.json");
        if let Ok(text) = std::fs::read_to_string(&old) {
            if let Ok(Value::Object(_)) = serde_json::from_str::<Value>(&text) {
                let _ = std::fs::rename(&old, &now);
            }
        }
    }
    now
}

impl Serve {
    fn presets(&self, cmd: &Value, name: &str) {
        let file = template_file();
        let mut presets = serde_json::Map::new();
        match std::fs::read_to_string(&file) {
            Ok(t) => match serde_json::from_str::<Value>(&t) {
                Ok(Value::Object(m)) => presets = m,
                Ok(_) => {}
                Err(_) => {
                    let bak = file.with_extension("json.corrupt");
                    if !bak.exists() {
                        let _ = std::fs::write(&bak, &t);
                        eprintln!("[presets] corrupt file backed up to templates.json.corrupt");
                    }
                }
            },
            Err(_) => {}
        }
        match name {
            "preset_save" => {
                let n = crate::jsstr::trim(&arg(cmd, "name")).to_string();
                let text = arg(cmd, "text");
                if n.is_empty() || crate::jsstr::trim(&text).is_empty() {
                    return self.fail(cmd, "preset_save: need name and text");
                }
                let over = presets.contains_key(&n);
                presets.insert(n.clone(), json!(text));
                let tmp = file.with_extension("json.tmp");
                let _ = std::fs::write(
                    &tmp,
                    serde_json::to_string_pretty(&Value::Object(presets)).unwrap(),
                );
                let _ = std::fs::rename(&tmp, &file);
                self.ok(cmd, json!({"name": n, "overwritten": over}));
            }
            "preset_list" => {
                let mut list: Vec<(String, String)> = presets
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            crate::jsstr::take16(
                                v.as_str().unwrap_or("").split('\n').next().unwrap_or(""),
                                60,
                            ),
                        )
                    })
                    .collect();
                list.sort_by(|a, b| crate::jsstr::locale_compare(&a.0, &b.0));
                self.ok(cmd, json!({"presets": list.into_iter().map(|(n, p)| json!({"name": n, "preview": p})).collect::<Vec<_>>()}));
            }
            _ => match presets.get(&arg(cmd, "name")) {
                Some(t) => self.ok(cmd, json!({"text": t})),
                None => self.fail(cmd, format!("preset not found: {}", js_field(cmd, "name"))),
            },
        }
    }

    fn hygiene_set(&self, cmd: &Value) {
        let (kind, name, enabled) = (
            arg(cmd, "kind"),
            arg(cmd, "name"),
            cmd["enabled"] == json!(true),
        );
        match kind.as_str() {
            "skill" => {
                let mut set = self.hygiene_disabled.lock().unwrap();
                let cfg = crate::config::load_config();
                let mut list: Vec<String> = cfg["disabledSkills"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                if enabled {
                    list.retain(|x| *x != name);
                } else if !list.contains(&name) {
                    list.push(name.clone());
                }
                let _ = crate::config::update_config(|m| {
                    m.insert("disabledSkills".into(), json!(list));
                });
                self.config.lock().unwrap()["disabledSkills"] = json!(list);
                if enabled {
                    set.retain(|x| *x != name);
                } else if !set.contains(&name) {
                    set.push(name.clone());
                }
            }
            "mcp" => {
                let mut servers = crate::config::load_config()["mcpServers"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                let Some(spec) = servers.get_mut(&name) else {
                    return self.fail(cmd, format!("hygiene: no MCP server \"{name}\""));
                };
                spec["enabled"] = json!(enabled);
                let s = Value::Object(servers);
                let _ = crate::config::update_config(|m| {
                    m.insert("mcpServers".into(), s.clone());
                });
                self.config.lock().unwrap()["mcpServers"] = s;
            }
            _ => return self.fail(cmd, format!("hygiene: bad kind \"{kind}\" (skill|mcp)")),
        }
        self.ok(
            cmd,
            json!({"kind": kind, "name": name, "enabled": enabled, "restart": kind == "mcp"}),
        );
    }

    fn hygiene_close_all(&self, cmd: &Value) {
        let idle: Vec<Value> = self
            .hygiene_items()
            .into_iter()
            .filter(|i| i["stale"] == json!(true))
            .collect();
        let cfg = crate::config::load_config();
        let mut list: Vec<String> = cfg["disabledSkills"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let mut servers = cfg["mcpServers"].as_object().cloned().unwrap_or_default();
        let mut touched = false;
        for it in &idle {
            let n = it["name"].as_str().unwrap_or("").to_string();
            if it["kind"] == "skill" {
                if !list.contains(&n) {
                    list.push(n.clone());
                }
                let mut d = self.hygiene_disabled.lock().unwrap();
                if !d.contains(&n) {
                    d.push(n);
                }
            } else if let Some(s) = servers.get_mut(&n) {
                s["enabled"] = json!(false);
                touched = true;
            }
        }
        let s = Value::Object(servers);
        let _ = crate::config::update_config(|m| {
            m.insert("disabledSkills".into(), json!(list));
            m.insert("mcpServers".into(), s.clone());
        });
        let mut c = self.config.lock().unwrap();
        c["disabledSkills"] = json!(list);
        c["mcpServers"] = s;
        drop(c);
        self.ok(cmd, json!({"closed": idle.len(), "restart": touched}));
    }

    /// The manager's "reopen all closed": every skill in `disabledSkills` and every MCP server
    /// switched off comes back. The mirror of `hygiene_close_all`, same restart caveat.
    fn hygiene_open_all(&self, cmd: &Value) {
        let cfg = crate::config::load_config();
        let list: Vec<String> = cfg["disabledSkills"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let opened_skills = list.len();
        let mut servers = cfg["mcpServers"].as_object().cloned().unwrap_or_default();
        let mut opened_mcp = 0;
        for (_, spec) in servers.iter_mut() {
            if spec["enabled"] == json!(false) {
                spec["enabled"] = json!(true);
                opened_mcp += 1;
            }
        }
        let s = Value::Object(servers);
        let _ = crate::config::update_config(|m| {
            m.insert("disabledSkills".into(), json!(Vec::<String>::new()));
            m.insert("mcpServers".into(), s.clone());
        });
        let mut c = self.config.lock().unwrap();
        c["disabledSkills"] = json!(Vec::<String>::new());
        c["mcpServers"] = s;
        drop(c);
        self.hygiene_disabled.lock().unwrap().clear();
        self.ok(
            cmd,
            json!({"opened": opened_skills + opened_mcp, "restart": opened_mcp > 0}),
        );
    }

    /// `/hygiene`'s threshold row (←→): set `hygieneDays` at runtime, 1–365. Answers with the
    /// full hygiene payload so the picker refreshes in the same round trip.
    fn hygiene_set_days(&self, cmd: &Value) {
        let days = cmd["days"].as_f64().unwrap_or(0.0);
        if !(1.0..=365.0).contains(&days) || days.fract() != 0.0 {
            return self.fail(cmd, "hygiene: days must be a whole number 1–365");
        }
        let _ = crate::config::update_config(|m| {
            m.insert("hygieneDays".into(), json!(days as i64));
        });
        *self.hygiene_days.lock().unwrap() = days;
        self.config.lock().unwrap()["hygieneDays"] = json!(days as i64);
        let snoozed = self.config.lock().unwrap()["hygieneSnooze"] == json!(true);
        self.ok(
            cmd,
            json!({"items": self.hygiene_items(), "days": jsnum(days), "snoozed": snoozed}),
        );
    }
}

/// ~/.tango/someday.json: [{id, createdAt, cwd, text}] — ideas kept for reference only.
/// Nothing reads it into the context and no model is ever shown it.
fn someday_file() -> std::path::PathBuf {
    crate::paths::tango_dir().join("someday.json")
}

/// Read the list: absent file or a JSON `null` is an empty list (fresh start); a file that
/// exists but cannot be read or parsed is `None` — a mutating command must not rewrite the
/// list from an empty guess and lose what is on disk. Only a list reads it as empty.
fn someday_load() -> Option<Vec<Value>> {
    let text = match std::fs::read_to_string(someday_file()) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Null) => Some(Vec::new()),
        Ok(v) => match v.as_array() {
            Some(a) => Some(a.clone()),
            None => None,
        },
        Err(_) => None,
    }
}

/// tmp + rename (the project's atomic write, as in config::save_config): a reader or a crash
/// never sees half a file, and a failed rename leaves the old list untouched.
fn someday_save(items: &[Value]) -> Result<(), String> {
    let dir = crate::paths::tango_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = someday_file();
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(&Value::Array(items.to_vec())).unwrap() + "\n")
        .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    crate::fs_retry::rename_retry(&tmp, &path).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&tmp);
    Ok(())
}

fn someday_arg(cmd: &Value, key: &str) -> String {
    crate::jsstr::trim(&arg(cmd, key)).to_string()
}

/// What one `/someday` command does to the list: `(items, added, removed)`. Pure, so the
/// rules are testable without a running serve. `add_text` is stored verbatim (a note that
/// reads like a command, `rm 1`, stays a note); `remove_id` is the safe way to delete — a
/// number shifts under your finger the moment the list changes.
fn someday_apply(
    mut items: Vec<Value>,
    arg: &str,
    add_text: Option<&str>,
    remove_id: &str,
    cwd: &str,
) -> Result<(Vec<Value>, Option<String>, Option<String>), String> {
    let push = |items: &mut Vec<Value>, text: String| {
        items.push(json!({
            "id": crate::session::uuid_v4(),
            "createdAt": crate::session::iso_of(std::time::SystemTime::now()),
            "cwd": cwd,
            "text": text,
        }));
    };
    if let Some(n) = arg.strip_prefix("rm ").map(crate::jsstr::trim) {
        let Ok(n) = n.parse::<usize>() else {
            return Err(format!("someday: rm needs a number from the list (got \"{n}\")"));
        };
        if n == 0 || n > items.len() {
            return Err(format!("someday: no entry {n} (1-{})", items.len()));
        }
        let gone = items.remove(n - 1);
        return Ok((items, None, gone["text"].as_str().map(String::from)));
    }
    if !remove_id.is_empty() {
        let Some(at) = items.iter().position(|it| it["id"].as_str() == Some(remove_id)) else {
            return Err(format!("someday: no entry with id {remove_id} (nothing was removed)"));
        };
        let gone = items.remove(at);
        return Ok((items, None, gone["text"].as_str().map(String::from)));
    }
    if let Some(t) = add_text {
        if !t.is_empty() {
            push(&mut items, t.to_string());
            return Ok((items, Some(t.to_string()), None));
        }
        return Ok((items, None, None));
    }
    if !arg.is_empty() {
        push(&mut items, arg.to_string());
        return Ok((items, Some(arg.to_string()), None));
    }
    Ok((items, None, None))
}

impl Serve {
    fn someday(&self, cmd: &Value) {
        let arg = someday_arg(cmd, "text");
        let add_text = cmd.get("addText").and_then(|v| v.as_str());
        let remove_id = someday_arg(cmd, "removeId");
        let items = match someday_load() {
            Some(list) => list,
            None => return self.fail(cmd, "someday: could not read the list, nothing was changed"),
        };
        let (next, added, removed) = match someday_apply(items, &arg, add_text, &remove_id, &self.cwd()) {
            Ok(v) => v,
            Err(e) => return self.fail(cmd, e),
        };
        let changed = added.is_some() || removed.is_some();
        if changed {
            if let Err(e) = someday_save(&next) {
                return self.fail(cmd, format!("someday: {e}"));
            }
        }
        self.ok(cmd, json!({ "items": someday_view(&next), "added": added, "removed": removed }));
    }
}

/// What the list shows: number, when, where, the text.
fn someday_view(items: &[Value]) -> Vec<Value> {
    items.iter().enumerate().map(|(i, it)| json!({ "n": i + 1, "id": it["id"], "createdAt": it["createdAt"], "cwd": it["cwd"], "text": it["text"] })).collect()
}

impl Serve {
    /// /login [grok], /logout [grok]: the Grok PKCE login beside the queue.
    pub(super) fn login_flow(self: Arc<Self>, logout: bool, provider: String, cmd: Value) {
        if !provider.is_empty() && provider != "grok" {
            return self.fail(
                &cmd,
                format!("login: unknown provider \"{provider}\" (grok)"),
            );
        }
        if logout {
            return match crate::grok_auth::logout() {
                Ok(()) => {
                    self.notice(self.ui(
                        "已退出 Grok 登录（~/.grok/auth.json 里的会话已移除）",
                        "Logged out of Grok (the session in ~/.grok/auth.json is removed)",
                    ));
                    self.ok(&cmd, json!({"provider": "grok", "loggedIn": false}))
                }
                Err(e) => self.fail(&cmd, e),
            };
        }
        if provider.is_empty() {
            return match crate::grok_auth::status() {
                Ok(s) if s["loggedIn"] == true => self.ok(&cmd, json!({"provider": "grok", "loggedIn": true, "email": s["email"], "expired": s["expired"]})),
                Ok(_) => self.fail(&cmd, "not logged in to Grok (/login grok)"),
                Err(e) => self.fail(&cmd, e),
            };
        }
        let zh = self.ui("zh", "en") == "zh";
        let r = crate::grok_auth::login(&|line: String| {
            let text = if zh {
                line.replace(
                    "grok login: opening the browser — if it does not open, visit",
                    "grok login：正在打开浏览器；没打开就访问",
                )
                .replace(
                    "waiting for the login in the browser (5 min) …",
                    "等待浏览器里完成登录（最多 5 分钟）…",
                )
            } else {
                line
            };
            self.notice(text);
        });
        match r {
            Ok(e) => {
                let email = e["email"].as_str().unwrap_or("").to_string();
                // The login switches this session to the session's flagship model, unless it is
                // on an xai model already (the one chosen stays). The config default is not
                // touched: `/model <id> save` is how a model becomes the default.
                let cur = self.model()["id"].as_str().unwrap_or("").to_string();
                let switched = if cur.starts_with("xai/") {
                    None
                } else {
                    crate::grok_auth::session_default_model().map(|m| {
                        let id = m["id"].as_str().unwrap_or("").to_string();
                        // an effort the new model does not take is dropped for this session only
                        let efforts = crate::reasoning::efforts_for(&m);
                        let dropped = {
                            let mut live = self.live.lock().unwrap();
                            match &live.effort {
                                Some(eff) if !efforts.contains(eff) => live.effort.take(),
                                _ => None,
                            }
                        };
                        self.switch_model(&m);
                        (id, dropped)
                    })
                };
                let msg = match &switched {
                    Some((id, _)) => self.ui(
                        &format!("✓ 已登录 Grok：{email} — 模型已切到 {id}"),
                        &format!("✓ Logged in to Grok: {email} — model switched to {id}"),
                    ),
                    None if cur.starts_with("xai/") => self.ui(
                        &format!("✓ 已登录 Grok：{email}（仍在 {cur}）"),
                        &format!("✓ Logged in to Grok: {email} (still on {cur})"),
                    ),
                    None => self.ui(
                        &format!("✓ 已登录 Grok：{email}（/model 选 xai/… 即可用）"),
                        &format!("✓ Logged in to Grok: {email} (pick an xai/… model with /model)"),
                    ),
                };
                self.notice(msg);
                let mut d = json!({"provider": "grok", "loggedIn": true, "email": email});
                if let Some((id, dropped)) = switched {
                    d["model"] = json!(id);
                    if let Some(x) = dropped {
                        d["effortDropped"] = json!(x);
                    }
                }
                self.ok(&cmd, d)
            }
            Err(e) => self.fail(&cmd, e),
        }
    }
}

#[cfg(test)]
mod someday_tests {
    use super::someday_apply;
    use serde_json::json;

    fn item(id: &str, text: &str) -> serde_json::Value {
        json!({"id": id, "createdAt": "2026-12-11T00:00:00Z", "cwd": "/w", "text": text})
    }

    #[test]
    fn add_text_stores_the_words_verbatim_even_when_they_look_like_a_command() {
        // the old path trimmed `text` and read a leading "rm " as a delete: a note that
        // says "rm 1" would remove an entry instead of being kept
        let list = vec![item("a", "先存着")];
        let (next, added, removed) = someday_apply(list, "", Some("rm 1"), "", "/w").unwrap();
        assert_eq!(next.len(), 2);
        assert_eq!(next[1]["text"], "rm 1");
        assert_eq!(added.as_deref(), Some("rm 1"));
        assert_eq!(removed, None);
        // and an empty addText changes nothing
        let (same, added, removed) = someday_apply(next.clone(), "", Some(""), "", "/w").unwrap();
        assert_eq!(same, next);
        assert!(added.is_none() && removed.is_none());
    }

    #[test]
    fn remove_id_deletes_that_entry_and_an_unknown_id_changes_nothing() {
        let list = vec![item("a", "一"), item("b", "二"), item("c", "三")];
        let (next, added, removed) = someday_apply(list.clone(), "", None, "b", "/w").unwrap();
        assert_eq!(next.len(), 2);
        assert_eq!(removed.as_deref(), Some("二"));
        assert!(added.is_none());
        assert!(next.iter().all(|i| i["id"] != "b"));
        let err = someday_apply(list.clone(), "", None, "zz", "/w").unwrap_err();
        assert!(err.contains("nothing was removed"), "{err}");
        assert!(!someday_apply(list, "", None, "", "/w").is_err(), "empty id is not a delete");
    }

    #[test]
    fn the_numbered_form_still_works_and_rejects_what_is_not_on_the_list() {
        let list = vec![item("a", "一"), item("b", "二")];
        let (next, _, removed) = someday_apply(list.clone(), "rm 2", None, "", "/w").unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(removed.as_deref(), Some("二"));
        assert!(someday_apply(list.clone(), "rm 5", None, "", "/w").is_err());
        assert!(someday_apply(list.clone(), "rm 0", None, "", "/w").is_err());
        assert!(someday_apply(list.clone(), "rm x", None, "", "/w").is_err());
    }

    #[test]
    fn a_bare_query_lists_and_a_plain_text_adds_it() {
        let list = vec![item("a", "一")];
        let (same, added, removed) = someday_apply(list.clone(), "", None, "", "/w").unwrap();
        assert_eq!(same, list);
        assert!(added.is_none() && removed.is_none());
        let (next, added, _) = someday_apply(list.clone(), "有空再做", None, "", "/w").unwrap();
        assert_eq!(next.len(), 2);
        assert_eq!(added.as_deref(), Some("有空再做"));
        assert_eq!(next[1]["cwd"], "/w", "where it was written down is kept");
        assert!(next[1]["id"].as_str().is_some_and(|id| id.len() >= 8), "each entry has an id");
    }
}
