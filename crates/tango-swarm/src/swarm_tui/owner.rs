//! Modal owner console. Indices and versions stay pinned until an explicit refresh.
use super::*;
use tango_swarm::util::uuid_v4;

#[derive(Clone, Debug)]
pub(super) struct Desk {
    bundle: Value,
    mail: Vec<Value>,
    pub(super) pack: Value,
    deliverables: Vec<Value>,
    pub(super) task_detail: Option<Value>,
    input: String,
    status: String,
    scroll: usize,
    retry: Option<(Value, String)>,
    pending: Option<(&'static str, Value)>,
}

fn index(s: &str) -> Option<usize> {
    s.parse::<usize>().ok()?.checked_sub(1)
}

impl Desk {
    pub(super) fn new(bundle: Value, mut mail: Vec<Value>) -> Self {
        mail.sort_by_key(|m| std::cmp::Reverse(m["createdAtMs"].as_i64()));
        Self { bundle, mail, pack: Value::Null, deliverables: vec![], task_detail: None, input: String::new(), status: String::new(),
            scroll: 0, retry: None, pending: None }
    }

    pub(super) fn open(client: &Client, id: String) -> Self {
        let args = json!({"swarmId":id});
        match client.request("swarm.get", args.clone()).and_then(|mut b| {
            let m = client.request("message.list", args.clone())?;
            let d = client.request("deliverable.list", args.clone())?;
            let list = client.request("task.list", args)?;
            if list["tasks"].is_array() { b["tasks"] = list["tasks"].clone(); }
            let mut desk = Self::new(b, m["messages"].as_array().cloned().unwrap_or_default());
            desk.deliverables = d["deliverables"].as_array().cloned().unwrap_or_default();
            Ok(desk)
        }) {
            Ok(desk) => desk,
            Err(e) => {
                let mut desk = Self::new(json!({"swarm":{"swarmId":id}}), vec![]);
                desk.status = format!("Unavailable: {e}");
                desk
            }
        }
    }

    fn posts(&self) -> impl Iterator<Item = &Value> {
        self.mail.iter().filter(|m| m["senderMemberId"] == self.bundle["owner"]["memberId"])
    }

    pub(super) fn parse(&self, line: &str) -> Result<(&'static str, Value), &'static str> {
        let line = line.trim();
        let swarm = &self.bundle["swarm"];
        if self.bundle["owner"]["memberId"] != format!("owner:{}", text(swarm,"swarmId")) {
            return Err("Owner unavailable; refresh first");
        }
        if line == "start" {
            return Ok(("swarm.launchWorkers", json!({"swarmId":swarm["swarmId"]})));
        }
        if line == "finish" {
            return Ok(("swarm.finishPreview", json!({"swarmId":swarm["swarmId"]})));
        }
        if line == "plan software" || line == "plan research" {
            let mode = line.split_once(' ').unwrap().1;
            return Ok(("swarm.plan", json!({"swarmId":swarm["swarmId"],"mode":mode})));
        }
        if let Some(value) = line.strip_prefix("issue ") {
            let mut parts = value.split("::").map(str::trim);
            let title = parts.next().unwrap_or("");
            if title.is_empty() { return Err("Use: issue TITLE :: description :: caps"); }
            let description = parts.next().unwrap_or("");
            let caps = parts.next().unwrap_or("code");
            let deps_raw = parts.next().unwrap_or("");
            let mut deps = Vec::new();
            for dep in deps_raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let id = if let Some(i) = index(dep.trim_start_matches(['T','t'])) {
                    self.bundle["tasks"].get(i).and_then(|t| t["taskId"].as_str())
                        .ok_or("Unknown dependency task number")?.to_string()
                } else if dep.starts_with("t-") { dep.to_string() }
                else { return Err("Dependencies use task numbers like T1,T2 or full t- IDs"); };
                deps.push(json!(id));
            }
            return Ok(("task.create", json!({
                "swarmId": swarm["swarmId"],
                "title": title,
                "description": description,
                "requiredCapabilities": caps.split(',').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>(),
                "dependsOn": deps,
            })));
        }
        let (kind, rest) = line.split_once(' ').ok_or("Missing target or text")?;
        let rest = rest.trim();
        let (target, body) = rest.split_once(' ').unwrap_or((rest, ""));
        if matches!(kind, "chat" | "supplement" | "steer" | "meeting" | "decision") && body.trim().is_empty() {
            return Err("Missing message text");
        }
        let mut args = json!({"swarmId":swarm["swarmId"]});
        let member = |s: &str| index(s).and_then(|i| self.bundle["members"][i]["memberId"].as_str()).ok_or("Unknown member number");
        let task = || index(target).and_then(|i| self.bundle["tasks"].get(i)).ok_or("Unknown task number");
        match kind {
            "chat" | "supplement" | "steer" => {
                let recipient = if kind == "chat" { member(target)? } else {
                    args["taskId"] = task()?["taskId"].clone();
                    task()?["assigneeMemberId"].as_str().ok_or("No assignee")?
                };
                args["recipientMemberId"] = json!(recipient);
                args["kind"] = json!(kind);
                args["text"] = json!(body.trim());
                Ok(("message.direct", args))
            }
            "meeting" | "broadcast" | "decision" => {
                args["goalVersion"] = swarm["goalVersion"].clone();
                args["kind"] = json!(kind);
                args["text"] = json!(if kind == "broadcast" { rest } else { body.trim() });
                if kind == "meeting" {
                    args["memberIds"] = json!(target.split(',').map(member).collect::<Result<Vec<_>, _>>()?);
                } else if kind == "decision" {
                    let post = index(target).and_then(|i| self.posts().nth(i)).ok_or("Unknown post number")?;
                    let p = &post["payload"];
                    if !p["threadId"].is_string() || p["goalVersion"] != swarm["goalVersion"] {
                        return Err("Select a current discussion post");
                    }
                    args["threadId"] = p["threadId"].clone();
                    args["expectedVersion"] = p["version"].clone();
                }
                Ok(("message.discuss", args))
            }
            "pause" | "resume" | "take" | "show" if body.is_empty() => {
                args["taskId"] = task()?["taskId"].clone();
                let method = match kind {
                    "pause" => "task.pause",
                    "resume" => "task.resume",
                    "take" => "task.humanTakeover",
                    _ => return Ok(("task.get", json!({"taskId":args["taskId"]}))),
                };
                Ok((method, args))
            }
            "retry" => {
                if body.trim().is_empty() { return Err("retry T reason: explain what was fixed"); }
                args["taskId"] = task()?["taskId"].clone();
                args["changedBy"] = json!("tui-owner");
                args["reason"] = json!(body.trim());
                Ok(("task.retry", args))
            }
            "edit" => {
                let (field, value) = body.trim().split_once(' ').ok_or("Use: edit T field value")?;
                let key = match field {
                    "title" | "description" | "risk" => field,
                    "priority" => field,
                    _ => return Err("editable fields: title, description, risk, priority"),
                };
                args["taskId"] = task()?["taskId"].clone();
                args["changedBy"] = json!("tui-owner");
                if key == "priority" {
                    args[key] = json!(value.trim().parse::<i64>().map_err(|_| "priority must be an integer")?);
                } else { args[key] = json!(value.trim()); }
                Ok(("task.update", args))
            }
            "deps" => {
                args["taskId"] = task()?["taskId"].clone();
                args["changedBy"] = json!("tui-owner");
                let mut deps = Vec::new();
                if !matches!(body.trim(), "" | "-" | "none") {
                    for token in body.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        let id = if let Some(i) = index(token.trim_start_matches(['T','t'])) {
                            self.bundle["tasks"].get(i).and_then(|t| t["taskId"].as_str())
                                .ok_or("Unknown dependency task number")?.to_string()
                        } else if token.starts_with("t-") { token.to_string() }
                        else { return Err("Dependencies use task numbers like T1,T2 or full t- IDs"); };
                        deps.push(json!(id));
                    }
                }
                args["dependsOn"] = json!(deps);
                Ok(("task.update", args))
            }
            "accept" | "reject" => {
                let criterion = target;
                if body.trim().is_empty() { return Err("accept|reject CRITERION note: give evidence note"); }
                args["criterionId"] = json!(criterion);
                args["status"] = json!(if kind == "accept" { "satisfied" } else { "failed" });
                args["evaluatedBy"] = json!("user");
                args["evidence"] = json!({
                    "confirmedByUser": true, "acceptedBy": "tui-owner",
                    "note": body.trim(), "recordedVia": "swarm-tui"
                });
                Ok(("acceptance.evaluate", args))
            }
            "review" | "partial" | "plan" | "abandon" => {
                let (closed, note) = body.split_once(' ').unwrap_or((body, ""));
                if closed != "CLOSED" || self.pack["swarmId"] != swarm["swarmId"] || self.pack["taskId"] != task()?["taskId"] || !self.pack["endedAtMs"].is_null() {
                    return Err("show task first; type CLOSED only after stopping all writers");
                }
                Ok(("task.handback", json!({"swarmId":swarm["swarmId"],"taskId":self.pack["taskId"],
                    "version":self.pack["version"],"editorClosed":true,"outcome":kind,"note":note})))
            }
            _ => Err("Unknown owner command"),
        }
    }

    pub(super) fn key(&mut self, code: KeyCode) -> Option<(&'static str, Value)> {
        match code {
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down => self.scroll += 1,
            KeyCode::Home => self.scroll = 0,
            KeyCode::Char(c) if self.pending.is_none() => self.input.push(c),
            KeyCode::Backspace => { self.pending = None; self.input.pop(); }
            KeyCode::Enter if self.pending.is_none() => {
                if self.input.trim() == "refresh" {
                    return Some(("refresh", Value::Null));
                }
                match self.parse(&self.input) {
                    Ok(request @ ("task.get", _) | request @ ("swarm.finishPreview", _)) => return Some(request),
                    Ok(request) => { self.pending = Some(request); self.scroll = 0; }
                    Err(e) => self.status = e.into(),
                }
            }
            KeyCode::F(2) => return self.pending.take(),
            _ => (),
        }
        None
    }

    pub(super) fn set_status(&mut self, status: &str) { self.status = status.into(); }

    pub(super) fn send(&mut self, client: &Client, method: &str, mut args: Value) {
        if method == "refresh" {
            let retry = self.retry.take();
            *self = Self::open(client, text(&self.bundle["swarm"], "swarmId"));
            self.retry = retry;
            return;
        }
        if method.starts_with("message.") {
            if self.retry.as_ref().map(|r| &r.0) != Some(&args) {
                self.retry = Some((args.clone(), uuid_v4()));
            }
            args["idempotencyKey"] = json!(self.retry.as_ref().unwrap().1);
        }
        let result = match client.request(method, args) {
            Ok(v) => v,
            Err(e) => { self.status = e.to_string(); return; }
        };
        self.input.clear();
        self.scroll = 0;
        if method == "task.get" {
            self.pack = result["humanHandoff"].clone();
            self.task_detail = Some(result.clone());
            self.status = format!("Task {} · {}", result["task"]["status"], if self.pack.is_null() {"details below"} else {"package + details below"});
        } else if method == "swarm.finishPreview" {
            let actions = result["nextActions"].as_array().into_iter().flatten()
                .filter_map(Value::as_str).collect::<Vec<_>>().join("; ");
            self.status = format!("readyToDeliver={} · incomplete={} · acceptancePending={} · approvals={} · {}",
                result["readyToDeliver"], result["incompleteTasks"].as_array().map_or(0, Vec::len),
                result["pendingAcceptance"], result["pendingApprovalIds"].as_array().map_or(0, Vec::len),
                if actions.is_empty() { "all clear".into() } else { actions });
        } else {
            *self = Self::open(client, text(&self.bundle["swarm"], "swarmId"));
            if method == "task.humanTakeover" { self.pack = result; }
            self.status = format!("{method} accepted · {}", self.status);
        }
    }

    pub(super) fn render(&self, width: usize, height: usize) -> Vec<String> {
        let mut rows = vec![];
        let mut add = |s: String| {
            let mut line = String::new();
            let mut cells = 0;
            for c in s.chars() {
                let w = c.width().unwrap_or(1);
                if cells + w > width { rows.push(std::mem::take(&mut line)); cells = 0; }
                line.push(if c.is_control() {' '} else {c});
                cells += w;
            }
            rows.push(line);
        };
        if let Some((method, args)) = &self.pending {
            add(format!("{method} {args}"));
        } else {
            add(format!("Owner · {} · goal v{}", self.bundle["swarm"]["swarmId"], self.bundle["swarm"]["goalVersion"]));
            add("chat M text | supplement T text | steer T text (interrupt & continue)".into());
            add("meeting M,M text | broadcast text | decision P text (not approval)".into());
            add("pause T | resume T | retry T reason | take T | show T | finish | refresh".into());
            add("issue TITLE :: desc :: caps :: [T-deps] | plan software|research | start workers".into());
            add("edit T title|description|risk|priority value | deps T T1,T2|none | finish | accept|reject CRITERION note".into());
            add("review/partial/plan/abandon T CLOSED note · stop all writers first".into());
            if let Some(view) = &self.task_detail {
                let t = &view["task"];
                add(format!("Task detail {} · {} · attempt {} · risk {} · priority {}",
                    text(t,"taskId"), text(t,"status"), t["attempt"], text(t,"risk"), t["priority"]));
                add(format!("  title: {}", text(t,"title")));
                if !text(t,"description").is_empty() { add(format!("  description: {}", text(t,"description"))); }
                if !t["requiredCapabilities"].is_null() { add(format!("  capabilities: {}", t["requiredCapabilities"])); }
                if !t["branch"].is_null() { add(format!("  branch: {} · worktree: {}", t["branch"], t["worktreePath"])); }
                for (i, a) in view["attempts"].as_array().into_iter().flatten().enumerate() {
                    add(format!("  history {}: attempt {} · {} · {} · {}", i + 1,
                        a["attempt"], text(a,"result"), text(a,"reason"),
                        a["evidence"].as_object().and_then(|e| e.get("reason")).and_then(Value::as_str).unwrap_or("")));
                }
                for (i, d) in view["deliverables"].as_array().into_iter().flatten().enumerate() {
                    add(format!("  deliverable {}: {} · {} · {} · evidence {}",
                        i + 1, text(d,"kind"), text(d,"summary"), text(d,"refUri"),
                        truncate(&d["evidence"].to_string(), width.saturating_sub(20))));
                }
            }
            if !self.pack.is_null() { add(self.pack.to_string()); }
            for (i,m) in self.bundle["members"].as_array().into_iter().flatten().enumerate() {
                add(format!("M{} {} {} {}", i+1, text(m,"name"), text(m,"status"), text(m,"memberId")));
            }
            for (i,t) in self.bundle["tasks"].as_array().into_iter().flatten().enumerate() {
                let deps = t["dependencies"].as_array().map(|a| a.iter().filter_map(Value::as_str)
                    .map(|id| self.bundle["tasks"].as_array().into_iter().flatten()
                        .position(|x| x["taskId"] == id).map(|n| format!("T{}", n+1)).unwrap_or_else(|| short(id)))
                    .collect::<Vec<_>>().join(",")).unwrap_or_default();
                add(format!("T{} {} {} → {}{}", i+1, text(t,"status"), text(t,"title"), text(t,"assigneeMemberId"),
                    if deps.is_empty() { String::new() } else { format!(" · depends on {deps}") }));
            }
            for a in self.bundle["acceptanceStates"].as_array().into_iter().flatten() {
                add(format!("A {} {} · {}", text(a,"criterionId"), text(a,"status"), text(a,"updatedBy")));
            }
            for (i, d) in self.deliverables.iter().enumerate() {
                add(format!("D{} {} {} · {} · {}", i + 1, text(d,"kind"), text(d,"summary"),
                    text(d,"refUri"), text(d,"deliverableId")));
            }
            for (i,m) in self.posts().enumerate() {
                add(format!("P{} {} → {} {}", i+1, text(m,"receipt"), text(m,"recipientMemberId"), m["payload"]));
                if m["receipt"] == "replied" {
                    if let Some(reply) = self.mail.iter().find(|r| r["intent"] == "reply" && r["correlationId"] == m["messageId"] && r["senderMemberId"] == m["recipientMemberId"] && r["recipientMemberId"] == m["senderMemberId"]) {
                        add(format!("  ↳ {}", text(&reply["payload"],"text")));
                    }
                }
            }
        }
        let n = height.saturating_sub(3);
        let start = self.scroll.min(rows.len().saturating_sub(n));
        let mut out: Vec<_> = rows.iter().skip(start).take(n).map(|l| truncate(l,width)).collect();
        out.resize(n, String::new());
        out.push(truncate(if self.pending.is_some() { "F2 confirm · Backspace edit · Esc exit" } else { "Enter preview · ↑↓ scroll · Esc exit" }, width));
        out.push(truncate(&self.status, width));
        let tail = self.input.chars().rev().take(width.saturating_sub(3)/2).collect::<Vec<_>>();
        out.push(truncate(&format!("> {}_", tail.into_iter().rev().collect::<String>()), width));
        out.truncate(height);
        out
    }
}
