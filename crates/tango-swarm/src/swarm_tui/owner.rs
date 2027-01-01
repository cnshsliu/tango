//! Modal owner console. Indices and versions stay pinned until an explicit refresh.
use super::*;
use tango_swarm::protocol::{ErrorCode, RpcError};
use tango_swarm::util::uuid_v4;

#[derive(Clone, Debug)]
pub(super) struct Desk {
    bundle: Value,
    mail: Vec<Value>,
    pub(super) pack: Value,
    deliverables: Vec<Value>,
    pub(super) task_detail: Option<Value>,
    focus: Option<Focus>,
    input: String,
    status: String,
    scroll: usize,
    retry: Option<(Value, String)>,
    pending: Option<(&'static str, Value)>,
}

/// Evidence pinned by an Attention `Enter`, supplied by the host inspect
/// request. The fact is the fresh authoritative read (a `task.get`,
/// `swarm.get` or `swarm.finishPreview` payload) and the goal version is the
/// one the desk bundle carried when the fact arrived. Writes are revalidated
/// against both immediately before they are dispatched.
#[derive(Clone, Debug)]
struct Focus {
    key: attention::Key,
    fact: Value,
    goal_version: Value,
}

/// Pinned baseline for `validate_fresh`: the goal version every write is
/// checked against, plus the task row / acceptance row for the write's own
/// target when one is pinned. Produced by `Desk::baseline_for`.
struct Baseline<'a> {
    goal_version: &'a Value,
    task: Option<&'a Value>,
    criterion: Option<&'a Value>,
}

fn index(s: &str) -> Option<usize> {
    s.parse::<usize>().ok()?.checked_sub(1)
}

impl Desk {
    pub(super) fn new(bundle: Value, mut mail: Vec<Value>) -> Self {
        mail.sort_by_key(|m| std::cmp::Reverse(m["createdAtMs"].as_i64()));
        Self { bundle, mail, pack: Value::Null, deliverables: vec![], task_detail: None, focus: None,
            input: String::new(), status: String::new(),
            scroll: 0, retry: None, pending: None }
    }

    pub(super) fn open(client: &Client, id: String) -> Self {
        Self::try_open(client, id.clone()).unwrap_or_else(|e| {
            let mut desk = Self::new(json!({"swarm":{"swarmId":id}}), vec![]);
            desk.status = format!("Unavailable: {e}");
            desk
        })
    }

    fn try_open(client: &Client, id: String) -> Result<Self, RpcError> {
        let b = Self::read_bundle(client, &id)?;
        let args = json!({"swarmId": id});
        let m = client.request("message.list", args.clone())?;
        let d = client.request("deliverable.list", args)?;
        let mut desk = Self::new(b, m["messages"].as_array().cloned().unwrap_or_default());
        desk.deliverables = d["deliverables"].as_array().cloned().unwrap_or_default();
        Ok(desk)
    }

    /// Fresh authoritative bundle for one swarm: the `swarm.get` payload with
    /// the `task.list` rows merged in, exactly what the desk renders.
    fn read_bundle(client: &Client, id: &str) -> Result<Value, RpcError> {
        let args = json!({"swarmId": id});
        client.request("swarm.get", args.clone()).and_then(|mut b| {
            let list = client.request("task.list", args)?;
            if list["tasks"].is_array() { b["tasks"] = list["tasks"].clone(); }
            Ok(b)
        })
    }

    /// Pin fresh evidence from an Attention `Enter` (host inspect) above the
    /// general mail. `fact` must be the fresh authoritative read for the key:
    /// a `task.get` for stall/exhausted-task rows, a `swarm.get` for a
    /// project pause, or a `swarm.finishPreview` for an acceptance row. Any
    /// scope mismatch with the desk or the key is rejected and nothing is
    /// pinned, so a changed decision can never be presented as current.
    pub(super) fn focus(&mut self, key: &attention::Key, fact: Value) -> Result<(), String> {
        let (swarm_id, kind, target) = key;
        if self.bundle["swarm"]["swarmId"].as_str() != Some(swarm_id) {
            return Err(format!("desk shows another project ({swarm_id} requested) · refresh first"));
        }
        let matches = match kind {
            attention::Kind::Stall => Self::task_fact_matches(&fact, swarm_id, target),
            attention::Kind::Pause if target != swarm_id => Self::task_fact_matches(&fact, swarm_id, target),
            attention::Kind::Pause => fact["swarm"]["swarmId"].as_str() == Some(swarm_id),
            attention::Kind::Acceptance => fact["swarmId"].as_str() == Some(swarm_id)
                && fact["acceptance"].as_array().is_some_and(|a| a.iter()
                    .any(|c| c["criterionId"].as_str() == Some(target))),
            // Approval decisions open pinned in the Approvals view; the desk
            // never hosts them.
            attention::Kind::Approval => false,
        };
        if !matches {
            return Err(format!("evidence does not match {swarm_id}/{target} · not shown"));
        }
        self.scroll = 0;
        self.focus = Some(Focus {
            key: key.clone(), fact,
            goal_version: self.bundle["swarm"]["goalVersion"].clone(),
        });
        Ok(())
    }

    fn task_fact_matches(fact: &Value, swarm_id: &str, task_id: &str) -> bool {
        fact["task"]["swarmId"].as_str() == Some(swarm_id)
            && fact["task"]["taskId"].as_str() == Some(task_id)
    }

    /// A pinned criterion row still matches a current one when the status is
    /// unchanged and, when the pinned row carries evidence (bundle rows from
    /// `swarm.get` do; `swarm.finishPreview` rows never do), the evidence is
    /// unchanged too.
    fn criterion_matches(pinned: &Value, current: &Value) -> bool {
        pinned["status"] == current["status"]
            && (!pinned.as_object().is_some_and(|o| o.contains_key("evidence"))
                || pinned["evidence"] == current["evidence"])
    }

    /// Revalidate a parsed write against the pinned evidence and the current
    /// desk bundle. Reads never fail here; a write fails closed when the goal
    /// version moved, the pinned task's status/attempt/lease no longer agrees
    /// with the current bundle, or the pinned criterion's status/evidence
    /// moved. This is the cheap cached-bundle check; `send` additionally
    /// re-reads the runtime and applies `validate_fresh` before dispatch.
    fn guard(&self, method: &str, args: &Value) -> Result<(), String> {
        if matches!(method, "task.get" | "swarm.finishPreview" | "refresh") { return Ok(()); }
        let Some(f) = &self.focus else { return Ok(()); };
        if self.bundle["swarm"]["goalVersion"] != f.goal_version {
            return Err("goal changed since inspection · refresh first".into());
        }
        let (swarm_id, kind, target) = &f.key;
        match kind {
            attention::Kind::Stall | attention::Kind::Pause if target != swarm_id => {
                if args["taskId"].as_str() == Some(target) {
                    let Some(current) = Self::bundle_task(&self.bundle, target) else {
                        return Err(format!("task {target} no longer exists · refresh first"));
                    };
                    let pinned = &f.fact["task"];
                    for key in ["status", "attempt", "leaseId"] {
                        if current[key] != pinned[key] {
                            return Err(format!("task {target} changed since inspection ({key}) · refresh first"));
                        }
                    }
                }
            }
            attention::Kind::Acceptance if method == "acceptance.evaluate"
                && args["criterionId"].as_str() == Some(target) => {
                let pinned = f.fact["acceptance"].as_array().into_iter().flatten()
                    .find(|c| c["criterionId"].as_str() == Some(target));
                let current = Self::bundle_criterion(&self.bundle, target);
                match (pinned, current) {
                    (Some(p), Some(c)) if Self::criterion_matches(p, c) => {}
                    _ => return Err(format!("criterion {target} changed since inspection · refresh first")),
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn bundle_task<'v>(bundle: &'v Value, task_id: &str) -> Option<&'v Value> {
        bundle["tasks"].as_array().into_iter().flatten()
            .find(|t| t["taskId"].as_str() == Some(task_id))
    }

    fn bundle_criterion<'v>(bundle: &'v Value, criterion_id: &str) -> Option<&'v Value> {
        bundle["acceptanceStates"].as_array().into_iter().flatten()
            .find(|c| c["criterionId"].as_str() == Some(criterion_id))
    }

    /// Pinned baseline for the pre-dispatch revalidation. The pinned
    /// inspection fact wins for the write's own target; otherwise the desk
    /// bundle as last refreshed is the pinned state, so every check still
    /// applies even when no fact is focused.
    fn baseline_for(&self, method: &str, args: &Value) -> Baseline<'_> {
        let goal_version = self.focus.as_ref().map(|f| &f.goal_version)
            .unwrap_or(&self.bundle["swarm"]["goalVersion"]);
        let task = args["taskId"].as_str().and_then(|id| {
            self.focus.as_ref()
                .filter(|f| f.fact["task"]["taskId"].as_str() == Some(id))
                .map(|f| &f.fact["task"])
                .or_else(|| Self::bundle_task(&self.bundle, id))
        });
        let criterion = if method == "acceptance.evaluate" {
            // The focus guard already checks preview status. Only the displayed
            // swarm.get bundle contains the evidence we must compare before F2.
            args["criterionId"].as_str().and_then(|id| Self::bundle_criterion(&self.bundle, id))
        } else { None };
        Baseline { goal_version, task, criterion }
    }

    /// Compare a freshly read bundle against the pinned baseline for the
    /// write about to be dispatched. Runs entirely on caller-supplied data so
    /// the rules are unit-testable without a runtime: the fresh `swarm.get`
    /// must still carry the pinned goal version; a write naming a task must
    /// find that task's status/attempt/lease unchanged; an
    /// `acceptance.evaluate` must find the criterion's status — and evidence,
    /// when the baseline carries it — unchanged. Any mismatch fails closed.
    fn validate_fresh(method: &str, args: &Value, fresh: &Value, base: &Baseline) -> Result<(), String> {
        if fresh["swarm"]["goalVersion"] != *base.goal_version {
            return Err("goal changed since inspection · refresh first".into());
        }
        if let (Some(task_id), Some(pinned)) = (args["taskId"].as_str(), base.task) {
            let Some(current) = Self::bundle_task(fresh, task_id) else {
                return Err(format!("task {task_id} no longer exists · refresh first"));
            };
            for key in ["status", "attempt", "leaseId"] {
                if current[key] != pinned[key] {
                    return Err(format!("task {task_id} changed since inspection ({key}) · refresh first"));
                }
            }
        }
        if method == "acceptance.evaluate" {
            if let (Some(cid), Some(pinned)) = (args["criterionId"].as_str(), base.criterion) {
                match Self::bundle_criterion(fresh, cid) {
                    Some(c) if Self::criterion_matches(pinned, c) => {}
                    Some(_) => return Err(format!("criterion {cid} changed since inspection (status/evidence) · refresh first")),
                    None => return Err(format!("criterion {cid} no longer exists · refresh first")),
                }
            }
        }
        Ok(())
    }

    /// `Client::request` wraps transport failures (i/o, timeout, runtime
    /// down) as `INTERNAL` carrying the client-error text, while the Runtime
    /// answering and declining keeps its own wire code. Only the first kind
    /// means the write outcome is unknown.
    fn classify_error(e: &RpcError) -> &'static str {
        if e.code == ErrorCode::Internal && (
            e.message.starts_with("client i/o error:")
                || e.message.starts_with("runtime request timed out")
                || e.message.starts_with("runtime is not running")
                || e.message.starts_with("failed to start runtime:")
                || e.message.starts_with("unsupported protocol:"))
        { "transport-unknown" } else { "refused" }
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
                    Ok(request) => match self.guard(request.0, &request.1) {
                        Ok(()) => { self.pending = Some(request); self.scroll = 0; }
                        Err(e) => self.status = e,
                    },
                    Err(e) => self.status = e.into(),
                }
            }
            KeyCode::F(2) => {
                let request = self.pending.take()?;
                match self.guard(request.0, &request.1) {
                    Ok(()) => return Some(request),
                    // Fail closed immediately before dispatch: the request is
                    // dropped, never sent, and the operator sees why.
                    Err(e) => { self.status = format!("Blocked · {e}"); return None; }
                }
            }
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
        // Staged fail-closed recheck against the cached bundle (cheap; also
        // runs at Enter and F2). The authoritative gate is below.
        if let Err(e) = self.guard(method, &args) {
            self.status = format!("Blocked · {e}");
            return;
        }
        // Pre-dispatch revalidation against the runtime, not the cached
        // bundle: a fresh `swarm.get` must still match the pinned goal
        // version and the write's task/criterion evidence before any mutation
        // is sent. A failed read fails closed too — nothing is dispatched
        // while the truth is unreachable. Reads skip this: they change
        // nothing, and `swarm.finishPreview` is explicitly a preview.
        if !matches!(method, "task.get" | "swarm.finishPreview") {
            let verdict = Self::read_bundle(client, &text(&self.bundle["swarm"], "swarmId"))
                .map(|fresh| {
                    let base = self.baseline_for(method, &args);
                    Self::validate_fresh(method, &args, &fresh, &base)
                });
            match verdict {
                Ok(Ok(())) => {}
                Ok(Err(e)) => { self.status = format!("Blocked · {e}"); return; }
                Err(e) => {
                    self.status = format!("Blocked · pre-write read failed · write not sent · refresh first ({e})");
                    return;
                }
            }
        }
        if method.starts_with("message.") {
            if self.retry.as_ref().map(|r| &r.0) != Some(&args) {
                self.retry = Some((args.clone(), uuid_v4()));
            }
            args["idempotencyKey"] = json!(self.retry.as_ref().unwrap().1);
        }
        let result = match client.request(method, args) {
            Ok(v) => v,
            Err(e) => {
                self.status = match Self::classify_error(&e) {
                    // The Runtime never answered (or the answer was lost): the
                    // write may or may not have been applied. Never replay;
                    // refresh to learn the truth.
                    "transport-unknown" => format!("{method}: transport error · outcome unknown · refresh before any retry (not replayed) · {e}"),
                    _ => format!("{method} refused by runtime · not applied · {e}"),
                };
                return;
            }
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
            self.status = format!("readyToDeliver={} (preview, not published) · incomplete={} · acceptancePending={} · approvals={} · {}",
                result["readyToDeliver"], result["incompleteTasks"].as_array().map_or(0, Vec::len),
                result["pendingAcceptance"], result["pendingApprovalIds"].as_array().map_or(0, Vec::len),
                if actions.is_empty() { "all clear".into() } else { actions });
        } else {
            // The mutation was accepted. Refresh from a fresh read; if that
            // read fails the write still stands — say so instead of erasing it.
            let retry = self.retry.take();
            match Self::try_open(client, text(&self.bundle["swarm"], "swarmId")) {
                Ok(mut fresh) => {
                    fresh.retry = retry;
                    *self = fresh;
                    if method == "task.humanTakeover" { self.pack = result; }
                    self.status = format!("{method} accepted · {}", self.status);
                }
                Err(e) => {
                    self.retry = retry;
                    self.status = format!("{method} accepted · refresh failed ({e}) · view stale, refresh before further writes");
                }
            }
        }
    }

    /// Full relevant evidence for the pinned Attention row, rendered above the
    /// command help and general mail. Every value comes from the fresh fact
    /// supplied at focus time; unknown fields are labelled, never invented.
    fn focus_lines(&self) -> Vec<String> {
        let Some(f) = &self.focus else { return vec![]; };
        let (swarm_id, kind, target) = &f.key;
        let mut lines = Vec::new();
        match (kind, target != swarm_id) {
            (attention::Kind::Stall, _) | (attention::Kind::Pause, true) => {
                let label = if matches!(kind, attention::Kind::Stall) { "stall" } else { "paused task" };
                lines.push(format!("▶ Inspecting {label} {target} · project {swarm_id}"));
                let t = &f.fact["task"];
                lines.push(format!("  task {} · {} · attempt {}{}",
                    text(t, "taskId"), text(t, "status"), t["attempt"],
                    t["leaseId"].as_str().map(|l| format!(" · lease {l}")).unwrap_or_default()));
                if !text(t, "title").is_empty() { lines.push(format!("  title: {}", text(t, "title"))); }
                for l in f.fact["leases"].as_array().into_iter().flatten() {
                    let progress = l["lastProgressAtMs"].as_i64()
                        .map(|p| format!(" · last progress {p}")).unwrap_or_else(|| " · last progress unknown".into());
                    let stalled = l["stalledEscalatedAtMs"].as_i64()
                        .map(|s| format!(" · stalled {s}")).unwrap_or_default();
                    lines.push(format!("  lease {} · {} · attempt {} · expires {}{}{}",
                        text(l, "leaseId"), text(l, "status"), l["attempt"], l["expiresAtMs"], progress, stalled));
                }
                let attempts = f.fact["attempts"].as_array().into_iter().flatten().collect::<Vec<_>>();
                if attempts.is_empty() { lines.push("  history: none recorded".into()); }
                for (i, a) in attempts.iter().enumerate() {
                    let evidence = a["evidence"].as_object().and_then(|e| e.get("reason")).and_then(Value::as_str).unwrap_or("");
                    lines.push(format!("  history {}: attempt {} · {} · {} · {}", i + 1,
                        a["attempt"], text(a, "result"), text(a, "reason"), evidence));
                }
                let deliverables = f.fact["deliverables"].as_array().into_iter().flatten().collect::<Vec<_>>();
                if deliverables.is_empty() { lines.push("  deliverables: none recorded".into()); }
                for (i, d) in deliverables.iter().enumerate() {
                    lines.push(format!("  deliverable {}: {} · {} · {} · evidence {}", i + 1,
                        text(d, "kind"), text(d, "summary"), text(d, "refUri"), d["evidence"]));
                }
            }
            (attention::Kind::Pause, false) => {
                lines.push(format!("▶ Inspecting project pause · {swarm_id}"));
                let s = &f.fact["swarm"];
                lines.push(format!("  state {} · paused at {}{}",
                    text(s, "state"), s["pauseDetail"]["atMs"],
                    s["pauseReason"].as_str().map(|r| format!(" · reason: {r}")).unwrap_or_default()));
                if let Some(blocked) = s["blockedReason"].as_str() { lines.push(format!("  blocked: {blocked}")); }
                if let Some(hint) = s["pauseDetail"]["hint"].as_str() { lines.push(format!("  hint: {hint}")); }
                if let Some(action) = s["pauseDetail"]["actionRequired"].as_str() { lines.push(format!("  action required: {action}")); }
                let exhausted = s["pauseDetail"]["exhaustedTaskIds"].as_array().into_iter().flatten()
                    .filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
                if !exhausted.is_empty() { lines.push(format!("  exhausted tasks: {exhausted}")); }
            }
            (attention::Kind::Acceptance, _) => {
                lines.push(format!("▶ Inspecting acceptance {target} · project {swarm_id}"));
                let row = f.fact["acceptance"].as_array().into_iter().flatten()
                    .find(|c| c["criterionId"].as_str() == Some(target));
                let def = self.bundle["swarm"]["acceptance"].as_array().into_iter().flatten()
                    .find(|d| d["id"].as_str() == Some(target));
                lines.push(format!("  criterion: {} · requiresUserConfirmation={}",
                    def.and_then(|d| d["text"].as_str()).unwrap_or("definition unknown in current view"),
                    def.and_then(|d| d["requiresUserConfirmation"].as_bool()).map(|b| b.to_string()).unwrap_or_else(|| "unknown".into())));
                match row {
                    Some(r) => {
                        lines.push(format!("  status {} · evaluatedBy {} · updated {}{}",
                            text(r, "status"),
                            r["evaluatedBy"].as_str().unwrap_or("unknown"),
                            r["updatedAtMs"],
                            r["evidence"].as_str().map(|e| format!(" · evidence {e}")).unwrap_or_default()));
                    }
                    None => lines.push("  status: unknown (missing from preview)".into()),
                }
                lines.push(format!("  preview: readyToDeliver={} (preview, not published) · pendingAcceptance={} · incomplete={}",
                    f.fact["readyToDeliver"], f.fact["pendingAcceptance"],
                    f.fact["incompleteTasks"].as_array().map_or(0, Vec::len)));
                let actions = f.fact["nextActions"].as_array().into_iter().flatten()
                    .filter_map(Value::as_str).collect::<Vec<_>>().join("; ");
                lines.push(if actions.is_empty() { "  next actions: none".into() } else { format!("  next actions: {actions}") });
            }
            // Approval rows are pinned in the Approvals view, never here; a
            // Stall can never equal its swarm ID in a validated focus.
            _ => {}
        }
        lines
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
            // The consequence of F2 is visible before anything is sent; nothing
            // auto-writes and Backspace still edits the request.
            add(format!("Will run → {method} {args}"));
        } else {
            add(format!("Owner · {} · goal v{}", self.bundle["swarm"]["swarmId"], self.bundle["swarm"]["goalVersion"]));
            for line in self.focus_lines() { add(line); }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn desk() -> Desk {
        Desk::new(json!({"swarm":{"swarmId":"s","goalVersion":3,"goal":"ship it","state":"running",
            "acceptance":[{"id":"c-1","text":"ships","requiresUserConfirmation":true}]},
            "owner":{"memberId":"owner:s"},
            "members":[{"memberId":"m"}],
            "tasks":[{"taskId":"t-1","status":"in_progress","attempt":2,"leaseId":"L1","title":"Fix login"},
                     {"taskId":"t-2","status":"pending","attempt":0,"title":"Other"}],
            "acceptanceStates":[{"criterionId":"c-1","status":"pending","evidence":null,"evaluatedBy":null,"updatedAtMs":10}]}),
            vec![json!({"senderMemberId":"owner:s","recipientMemberId":"m","receipt":"queued",
                "payload":{"text":"earlier note"},"messageId":"mm"})])
    }

    fn stall_key() -> attention::Key { ("s".into(), attention::Kind::Stall, "t-1".into()) }

    fn task_fact() -> Value {
        json!({"task":{"taskId":"t-1","swarmId":"s","status":"in_progress","attempt":2,"leaseId":"L1","title":"Fix login"},
            "leases":[{"leaseId":"L1","status":"active","attempt":2,"expiresAtMs":900,
                "lastProgressAtMs":10,"stalledEscalatedAtMs":50}],
            "attempts":[{"attempt":1,"result":"failed","reason":"tests failed","evidence":{"reason":"exit 1"}}],
            "deliverables":[{"kind":"test","summary":"unit passed","refUri":"git:abc","evidence":{"exitCode":0}}]})
    }

    fn preview_fact() -> Value {
        json!({"swarmId":"s","state":"running","goal":"ship it","readyToDeliver":false,
            "incompleteTasks":[],"pendingAcceptance":1,"activeLeases":0,"activeWriters":0,
            "queuedIntegration":0,"pendingApprovalIds":[],
            "acceptance":[{"criterionId":"c-1","status":"pending","evaluatedBy":null,"updatedAtMs":10}],
            "nextActions":["wait for active work: leases=1, writers=0"]})
    }

    fn type_and_enter(desk: &mut Desk, line: &str) {
        for c in line.chars() { assert!(desk.key(KeyCode::Char(c)).is_none()); }
        assert!(desk.key(KeyCode::Enter).is_none());
    }

    /// A fresh `swarm.get` + `task.list` bundle as the runtime would return
    /// it at pre-dispatch revalidation time (acceptance rows carry evidence,
    /// matching `collab::swarm_get`).
    fn fresh_bundle() -> Value {
        json!({"swarm":{"swarmId":"s","goalVersion":3,"state":"running"},
            "tasks":[{"taskId":"t-1","status":"in_progress","attempt":2,"leaseId":"L1","title":"Fix login"},
                     {"taskId":"t-2","status":"pending","attempt":0,"title":"Other"}],
            "acceptanceStates":[{"criterionId":"c-1","status":"pending","evidence":null,"updatedBy":null,"updatedAtMs":10}]})
    }

    #[test]
    fn owner_focus_rejects_mismatched_evidence() {
        let mut d = desk();
        // Wrong swarm and wrong task in a task.get fact.
        assert!(d.focus(&stall_key(), json!({"task":{"taskId":"t-1","swarmId":"other"}})).is_err());
        assert!(d.focus(&stall_key(), json!({"task":{"taskId":"t-2","swarmId":"s"}})).is_err());
        // Acceptance preview without the pinned criterion or swarm.
        assert!(d.focus(&("s".into(), attention::Kind::Acceptance, "c-1".into()), preview_fact()).is_ok());
        let mut missing = preview_fact();
        missing["acceptance"] = json!([]);
        assert!(d.focus(&("s".into(), attention::Kind::Acceptance, "c-1".into()), missing).is_err());
        assert!(d.focus(&("s".into(), attention::Kind::Acceptance, "c-1".into()),
            json!({"swarmId":"other","acceptance":[{"criterionId":"c-1"}]})).is_err());
        // Project pause: swarm.get must name this swarm.
        let pause_key = |target: &str| ("s".into(), attention::Kind::Pause, target.to_string());
        assert!(d.focus(&pause_key("s"), json!({"swarm":{"swarmId":"other"}})).is_err());
        assert!(d.focus(&pause_key("s"), json!({"swarm":{"swarmId":"s"}})).is_ok());
        // Approvals never open in the desk.
        assert!(d.focus(&("s".into(), attention::Kind::Approval, "ap-1".into()), json!({})).is_err());
        // Desk opened on another project refuses every key.
        let mut other = desk();
        other.bundle["swarm"]["swarmId"] = json!("other");
        assert!(other.focus(&stall_key(), task_fact()).is_err());
    }

    #[test]
    fn owner_focus_renders_task_evidence_above_help_and_mail() {
        let mut d = desk();
        d.focus(&stall_key(), task_fact()).unwrap();
        let lines = d.render(100, 40);
        let joined = lines.join("\n");
        let evidence_at = |needle: &str| lines.iter().position(|l| l.contains(needle)).unwrap();
        let help_at = evidence_at("chat M text");
        let mail_at = evidence_at("earlier note");
        assert!(joined.contains("▶ Inspecting stall t-1"));
        assert!(evidence_at("lease L1") < help_at);
        assert!(evidence_at("history 1: attempt 1 · failed") < help_at);
        assert!(evidence_at("deliverable 1: test") < help_at);
        assert!(help_at < mail_at, "help stays above general mail");
        // Scrolling reaches the mail below the evidence.
        for _ in 0..40 { d.key(KeyCode::Down); }
        let scrolled = d.render(100, 10).join("\n");
        assert!(scrolled.contains("earlier note"), "{scrolled}");
    }

    #[test]
    fn owner_focus_renders_project_pause_reason_and_hint() {
        let mut d = desk();
        let key = ("s".into(), attention::Kind::Pause, "s".into());
        d.focus(&key, json!({"swarm":{"swarmId":"s","state":"paused","pauseReason":"upstream_unavailable",
            "blockedReason":"model route down",
            "pauseDetail":{"reason":"upstream_unavailable","atMs":70,"hint":"resume after routing",
                "actionRequired":"task.retry","exhaustedTaskIds":["t-1"]}}})).unwrap();
        let joined = d.render(100, 40).join("\n");
        assert!(joined.contains("▶ Inspecting project pause"));
        assert!(joined.contains("upstream_unavailable"));
        assert!(joined.contains("model route down"));
        assert!(joined.contains("hint: resume after routing"));
        assert!(joined.contains("action required: task.retry"));
        assert!(joined.contains("exhausted tasks: t-1"));
    }

    #[test]
    fn owner_focus_renders_criterion_evidence_and_preview_next_actions() {
        let mut d = desk();
        let key = ("s".into(), attention::Kind::Acceptance, "c-1".into());
        d.focus(&key, preview_fact()).unwrap();
        let joined = d.render(100, 40).join("\n");
        assert!(joined.contains("▶ Inspecting acceptance c-1"));
        assert!(joined.contains("criterion: ships · requiresUserConfirmation=true"));
        assert!(joined.contains("status pending"));
        assert!(joined.contains("readyToDeliver=false (preview, not published)"));
        assert!(joined.contains("wait for active work: leases=1, writers=0"));
        // The unknown-definition case is labelled, not invented.
        let mut d = desk();
        d.bundle["swarm"]["acceptance"] = json!([]);
        d.focus(&key, preview_fact()).unwrap();
        assert!(d.render(100, 40).join("\n").contains("definition unknown in current view"));
    }

    #[test]
    fn owner_guard_blocks_write_when_pinned_task_changed() {
        let mut d = desk();
        d.focus(&stall_key(), task_fact()).unwrap();
        // Enter stages the write; a task change before F2 drops it, unsent.
        type_and_enter(&mut d, "pause 1");
        assert!(d.pending.is_some());
        d.bundle["tasks"][0]["status"] = json!("completed");
        assert!(d.key(KeyCode::F(2)).is_none());
        assert!(d.pending.is_none());
        assert!(d.status.contains("changed since inspection"), "{}", d.status);
        // A changed attempt or lease is blocked the same way, already at Enter.
        for (key, val) in [("attempt", json!(3)), ("leaseId", json!("L2"))] {
            let mut d = desk();
            d.focus(&stall_key(), task_fact()).unwrap();
            d.bundle["tasks"][0][key] = val;
            type_and_enter(&mut d, "pause 1");
            assert!(d.pending.is_none());
            assert!(d.status.contains("changed since inspection"), "{}: {}", key, d.status);
        }
        // A pinned task that disappeared from the bundle fails closed even if
        // a request naming it reaches the guard directly.
        let mut d = desk();
        d.focus(&stall_key(), task_fact()).unwrap();
        d.bundle["tasks"] = json!([]);
        assert!(d.guard("task.pause", &json!({"taskId":"t-1"})).unwrap_err().contains("no longer exists"));
    }

    #[test]
    fn owner_guard_blocks_write_when_goal_changed() {
        let mut d = desk();
        d.focus(&stall_key(), task_fact()).unwrap();
        d.bundle["swarm"]["goalVersion"] = json!(4);
        type_and_enter(&mut d, "pause 1");
        assert!(d.pending.is_none());
        assert!(d.status.contains("goal changed"), "{}", d.status);
    }

    #[test]
    fn owner_guard_allows_unrelated_task_and_reads() {
        let mut d = desk();
        d.focus(&stall_key(), task_fact()).unwrap();
        type_and_enter(&mut d, "pause 2");
        let (method, args) = d.key(KeyCode::F(2)).expect("unrelated task write passes the guard");
        assert_eq!(method, "task.pause");
        assert_eq!(args["taskId"], "t-2");
        // Reads of the pinned task are never blocked by the guard.
        let mut d = desk();
        d.focus(&stall_key(), task_fact()).unwrap();
        d.bundle["tasks"][0]["status"] = json!("completed");
        for c in "show 1".chars() { assert!(d.key(KeyCode::Char(c)).is_none()); }
        let (method, _) = d.key(KeyCode::Enter).expect("reads stay allowed");
        assert_eq!(method, "task.get");
    }

    #[test]
    fn owner_guard_blocks_acceptance_when_criterion_changed() {
        let key = ("s".into(), attention::Kind::Acceptance, "c-1".into());
        let mut d = desk();
        d.focus(&key, preview_fact()).unwrap();
        type_and_enter(&mut d, "accept c-1 checked screenshots");
        assert!(d.pending.is_some());
        d.bundle["acceptanceStates"][0]["status"] = json!("satisfied");
        assert!(d.key(KeyCode::F(2)).is_none());
        assert!(d.status.contains("criterion c-1 changed"), "{}", d.status);
        // Unchanged: Enter then F2 dispatches exactly the evaluation.
        let mut d = desk();
        d.focus(&key, preview_fact()).unwrap();
        type_and_enter(&mut d, "accept c-1 checked screenshots");
        let (method, args) = d.key(KeyCode::F(2)).expect("fresh criterion dispatches");
        assert_eq!(method, "acceptance.evaluate");
        assert_eq!(args["criterionId"], "c-1");
        assert_eq!(args["status"], "satisfied");
        assert_eq!(args["evidence"]["recordedVia"], "swarm-tui");
    }

    #[test]
    fn owner_validate_fresh_blocks_goal_change_even_without_focus() {
        // No focused fact: the desk bundle itself is the pinned baseline, and
        // a fresh read showing a moved goal version blocks the write.
        let d = desk();
        let args = json!({"taskId":"t-1"});
        let mut fresh = fresh_bundle();
        fresh["swarm"]["goalVersion"] = json!(4);
        let base = d.baseline_for("task.pause", &args);
        assert!(Desk::validate_fresh("task.pause", &args, &fresh, &base)
            .unwrap_err().contains("goal changed"));
        // With a focused fact the pinned goal version is the one from
        // inspection, not the cached bundle.
        let mut d = desk();
        d.focus(&stall_key(), task_fact()).unwrap();
        let fresh = fresh_bundle();
        let base = d.baseline_for("task.pause", &args);
        assert!(Desk::validate_fresh("task.pause", &args, &fresh, &base).is_ok());
    }

    #[test]
    fn owner_validate_fresh_blocks_task_change_against_pinned_fact() {
        let mut d = desk();
        d.focus(&stall_key(), task_fact()).unwrap();
        let args = json!({"taskId":"t-1"});
        for (key, val) in [("status", json!("completed")), ("attempt", json!(3)), ("leaseId", json!("L2"))] {
            let mut fresh = fresh_bundle();
            fresh["tasks"][0][key] = val;
            let base = d.baseline_for("task.pause", &args);
            assert!(Desk::validate_fresh("task.pause", &args, &fresh, &base)
                .unwrap_err().contains(&format!("({key})")), "{key}");
        }
        // The pinned task vanishing from the fresh read fails closed.
        let mut fresh = fresh_bundle();
        fresh["tasks"] = json!([]);
        let base = d.baseline_for("task.pause", &args);
        assert!(Desk::validate_fresh("task.pause", &args, &fresh, &base)
            .unwrap_err().contains("no longer exists"));
        // An unchanged fresh read matches the pinned fact and dispatches.
        let base = d.baseline_for("task.pause", &args);
        assert!(Desk::validate_fresh("task.pause", &args, &fresh_bundle(), &base).is_ok());
    }

    #[test]
    fn owner_validate_fresh_prefers_pinned_fact_and_falls_back_to_bundle() {
        let mut d = desk();
        d.focus(&stall_key(), task_fact()).unwrap();
        // The cached bundle advanced without the desk refreshing; the pinned
        // fact is still the baseline for the pinned task's write.
        d.bundle["tasks"][0]["attempt"] = json!(5);
        let args = json!({"taskId":"t-1"});
        let base = d.baseline_for("task.pause", &args);
        assert!(Desk::validate_fresh("task.pause", &args, &fresh_bundle(), &base).is_ok());
        // A write with no pinned fact for its target falls back to the cached
        // bundle row, so a fresh move on that task is caught.
        let args = json!({"taskId":"t-2"});
        let base = d.baseline_for("task.pause", &args);
        let mut fresh = fresh_bundle();
        fresh["tasks"][1]["status"] = json!("running");
        assert!(Desk::validate_fresh("task.pause", &args, &fresh, &base)
            .unwrap_err().contains("(status)"));
    }

    #[test]
    fn owner_validate_fresh_blocks_acceptance_status_and_evidence_change() {
        let args = json!({"criterionId":"c-1","status":"satisfied"});
        // With the finishPreview pinned: a fresh status move blocks.
        let mut d = desk();
        let key = ("s".into(), attention::Kind::Acceptance, "c-1".into());
        d.focus(&key, preview_fact()).unwrap();
        let mut fresh = fresh_bundle();
        fresh["acceptanceStates"][0]["status"] = json!("satisfied");
        let base = d.baseline_for("acceptance.evaluate", &args);
        assert!(Desk::validate_fresh("acceptance.evaluate", &args, &fresh, &base)
            .unwrap_err().contains("criterion c-1 changed"));
        // Unchanged: the fresh read still shows the pinned pending status.
        let base = d.baseline_for("acceptance.evaluate", &args);
        assert!(Desk::validate_fresh("acceptance.evaluate", &args, &fresh_bundle(), &base).is_ok());
        let mut changed = fresh_bundle();
        changed["acceptanceStates"][0]["evidence"] = json!({"note":"new evidence"});
        assert!(Desk::validate_fresh("acceptance.evaluate", &args, &changed, &base).is_err());
        // No focused fact: the bundle row is the baseline and carries
        // evidence, so a status-equal evidence move still blocks.
        let mut d = desk();
        d.bundle["acceptanceStates"][0]["evidence"] = json!({"note":"checked"});
        let base = d.baseline_for("acceptance.evaluate", &args);
        let mut fresh = fresh_bundle();
        fresh["acceptanceStates"][0]["evidence"] = json!({"note":"checked by someone else"});
        assert!(Desk::validate_fresh("acceptance.evaluate", &args, &fresh, &base)
            .unwrap_err().contains("status/evidence"));
        // Evidence untouched → dispatch.
        let mut fresh = fresh_bundle();
        fresh["acceptanceStates"][0]["evidence"] = json!({"note":"checked"});
        assert!(Desk::validate_fresh("acceptance.evaluate", &args, &fresh, &base).is_ok());
    }

    #[test]
    fn owner_error_classification_distinguishes_refusal_from_transport() {
        let refused = RpcError::new(ErrorCode::Conflict, "goal version mismatch");
        assert_eq!(Desk::classify_error(&refused), "refused");
        let refused = RpcError::new(ErrorCode::NotFound, "task not found");
        assert_eq!(Desk::classify_error(&refused), "refused");
        // `Client::request` wraps transport failures as INTERNAL with the
        // client-error text; those are the unknown-outcome cases.
        for msg in ["runtime request timed out", "client i/o error: broken pipe",
            "runtime is not running", "failed to start runtime: spawn"] {
            let e = RpcError::new(ErrorCode::Internal, msg);
            assert_eq!(Desk::classify_error(&e), "transport-unknown", "{msg}");
        }
        let internal = RpcError::new(ErrorCode::Internal, "database locked");
        assert_eq!(Desk::classify_error(&internal), "refused");
    }

    #[test]
    fn owner_pending_shows_consequence_without_auto_write() {
        let mut d = desk();
        d.focus(&stall_key(), task_fact()).unwrap();
        type_and_enter(&mut d, "retry 1 fixed the cause");
        let lines = d.render(100, 10).join("\n");
        assert!(lines.contains("Will run → task.retry"), "{lines}");
        assert!(lines.contains("F2 confirm"), "{lines}");
        // Esc-style cancellation: Backspace clears the staged request; F2
        // without a pending write dispatches nothing.
        assert!(d.key(KeyCode::F(2)).is_some());
        assert!(d.key(KeyCode::F(2)).is_none());
    }
}
