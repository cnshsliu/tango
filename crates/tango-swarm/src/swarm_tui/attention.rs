//! Attention queue facts, ordering and identities.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone,Copy,Debug,Eq,PartialEq,Ord,PartialOrd)]
pub(super) enum Kind { Approval, Pause, Stall, Acceptance }
pub(super) type Key = (String, Kind, String);
#[derive(Clone,Debug)]
pub(super) struct Row { pub key: Key, pub at: Option<i64>, pub reason: String, pub action: &'static str }

pub(super) fn row(kind: Kind, swarm: &str, target: &str, at: Option<i64>) -> Row {
    Row { key: (swarm.into(),kind,target.into()), at, reason: String::new(),
        action: match kind { Kind::Approval => "Review scope", Kind::Pause => "Inspect pause",
            Kind::Stall => "Inspect progress", Kind::Acceptance => "Check evidence" } }
}

pub(super) fn ordered(mut rows: Vec<Row>) -> Vec<Row> {
    rows.sort_by(|a,b| (a.key.1,a.at.unwrap_or(i64::MAX),&a.key)
        .cmp(&(b.key.1,b.at.unwrap_or(i64::MAX),&b.key)));
    let mut seen = std::collections::BTreeSet::new();
    rows.retain(|r| seen.insert(r.key.clone()));
    rows
}

/// Current evidence inputs for one projection pass, keyed by full IDs so the
/// Task 4 background cache can fill them by `(method, swarm, task)` lookups.
pub(super) struct Evidence {
    pub now_ms: i64,
    /// `swarm.list` payload (`{"swarms":[…]}`).
    pub swarms: Value,
    /// Global `approval.list {}` payload (`{"approvals":[…]}`); `None` when the
    /// read has not succeeded yet.
    pub approvals: Option<Value>,
    /// `swarm.get` payloads by swarm ID.
    pub swarm_get: BTreeMap<String, Value>,
    /// `task.get` payloads (including `leases`) by (swarm ID, task ID) for
    /// currently leased tasks.
    pub task_get: BTreeMap<(String, String), Value>,
    /// `swarm.finishPreview` payloads by swarm ID.
    pub finish_preview: BTreeMap<String, Value>,
}

/// The attention queue for one snapshot: current, deduplicated rows plus every
/// project or fact that could not be checked. Missing data is reported as
/// incomplete coverage, never as evidence of a decision.
pub(super) struct Projection {
    pub rows: Vec<Row>,
    pub incomplete: Vec<String>,
}

/// Swarm states that no longer accept human intervention through the queue.
const TERMINAL: [&str; 3] = ["completed", "cancelled", "failed"];

fn nonempty_id(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

fn stalled(l:&Value,id:&str,now:i64)->bool {
    l["status"]=="active" && l["leaseId"]==id && l["expiresAtMs"].as_i64().is_some_and(|t| t>now)
        && l["stalledEscalatedAtMs"].as_i64().is_some_and(|at|
            l["lastProgressAtMs"].as_i64().is_some_and(|p| p<=at))
}

fn needs_owner(p:&Value,status:&str,explicit:bool)->bool {
    p["state"]=="running" && p["incompleteTasks"]==json!([]) && p["pendingApprovalIds"]==json!([])
        && ["activeLeases","activeWriters","queuedIntegration"].iter().all(|k| p[*k]==0)
        && (status=="failed" || (status=="pending" && explicit))
}

/// Whether a project is a settled delivery candidate that needs a
/// `swarm.finishPreview` read at all: running, no unfinished tasks and at
/// least one acceptance criterion in the current definition. Paused projects,
/// projects with ordinary work in flight and malformed `swarm.get` payloads
/// never queue a preview read. The Task 4 background cache uses this to bound
/// detail reads.
pub(super) fn needs_finish_preview(detail:&Value)->bool {
    let swarm = &detail["swarm"];
    if swarm["state"]!="running" { return false }
    let Some(tasks) = detail["tasks"].as_array() else { return false };
    if tasks.iter().any(|t| !matches!(nonempty_id(&t["status"]),Some("completed"|"cancelled"))) {
        return false;
    }
    swarm["acceptance"].as_array().is_some_and(|a| a.iter()
        .any(|d| nonempty_id(&d["id"]).is_some()))
}

fn join_reason(parts: impl IntoIterator<Item = Option<String>>) -> String {
    parts.into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
}

/// Project current Runtime evidence onto the attention queue. Only current,
/// in-scope matches become rows; everything else is reported as incomplete.
pub(super) fn project(e: &Evidence) -> Projection {
    let mut rows = Vec::new();
    let mut incomplete = Vec::new();
    let Some(swarms) = e.swarms["swarms"].as_array() else {
        incomplete.push("swarm.list malformed".into());
        return Projection { rows: Vec::new(), incomplete };
    };
    for s in swarms {
        if nonempty_id(&s["swarmId"]).is_none() {
            incomplete.push("swarm.list row without swarmId".into());
        }
    }
    let live: BTreeMap<&str, &Value> = swarms.iter()
        .filter_map(|s| nonempty_id(&s["swarmId"]).map(|id| (id, s))).collect();

    // Approvals: pending only, current project, exact IDs, non-terminal scope.
    match &e.approvals {
        None => incomplete.push("approval.list unavailable".into()),
        Some(payload) => match payload["approvals"].as_array() {
            None => incomplete.push("approval.list malformed".into()),
            Some(list) => for a in list {
                let (Some(approval_id), Some(swarm_id)) =
                    (nonempty_id(&a["approvalId"]), nonempty_id(&a["swarmId"])) else {
                    incomplete.push(format!("approval without swarmId/approvalId: {a}"));
                    continue;
                };
                if a["status"] != "pending" { continue; }
                let Some(project) = live.get(swarm_id) else {
                    incomplete.push(format!("approval {approval_id} for unknown swarm {swarm_id}"));
                    continue;
                };
                if TERMINAL.contains(&nonempty_id(&project["state"]).unwrap_or("")) { continue; }
                let mut r = row(Kind::Approval, swarm_id, approval_id,
                    a["createdAtMs"].as_i64());
                r.reason = join_reason([
                    nonempty_id(&a["kind"]).map(str::to_string)
                        .or_else(|| Some("kind unknown".into())),
                    a["subject"]["decisionBrief"]["scope"].as_str().map(str::to_string)
                        .or_else(|| Some("scope unknown".into())),
                ]);
                rows.push(r);
            }
        }
    }

    for s in swarms {
        let Some(swarm_id) = nonempty_id(&s["swarmId"]) else { continue };
        // Skip terminal projects first: they accept no queue rows.
        if TERMINAL.contains(&nonempty_id(&s["state"]).unwrap_or("")) { continue; }
        let Some(detail) = e.swarm_get.get(swarm_id) else {
            incomplete.push(format!("{swarm_id}: swarm.get missing"));
            continue;
        };
        let swarm = &detail["swarm"];
        if nonempty_id(&swarm["swarmId"]) != Some(swarm_id) {
            incomplete.push(format!("{swarm_id}: mismatched swarm.get scope"));
            continue;
        }
        let Some(tasks) = detail["tasks"].as_array() else {
            incomplete.push(format!("{swarm_id}: swarm.get tasks missing"));
            continue;
        };
        let unfinished: BTreeMap<&str, &Value> = tasks.iter()
            .filter(|t| !matches!(nonempty_id(&t["status"]), Some("completed" | "cancelled")))
            .filter_map(|t| nonempty_id(&t["taskId"]).map(|id| (id, t))).collect();

        // Pauses: one row per exhausted unfinished task; a single project row
        // only when the Runtime itself requested intervention and no exhausted
        // task explains the pause. Cooperative pauses and cooldowns (a pauseId
        // or a non-runtime requester) stay outside the queue.
        let mut exhausted: BTreeSet<&str> = BTreeSet::new();
        if swarm["state"] == "paused" && swarm["pauseDetail"].is_object() {
            let pause = &swarm["pauseDetail"];
            let at = pause["atMs"].as_i64();
            if let Some(ids) = pause["exhaustedTaskIds"].as_array() {
                for id in ids {
                    let Some(task_id) = nonempty_id(id) else { continue };
                    let Some(task) = unfinished.get(task_id) else { continue };
                    if !exhausted.insert(task_id) { continue; }
                    let attempt = task["attempt"].as_i64().unwrap_or(0);
                    let mut r = row(Kind::Pause, swarm_id, task_id, at);
                    r.reason = match task["maxAttempts"].as_i64()
                        .or_else(|| swarm["maxAttempts"].as_i64()) {
                        Some(cap) => format!("Attempts exhausted {attempt}/{cap}"),
                        None => format!("Attempts exhausted {attempt}"),
                    };
                    rows.push(r);
                }
            }
            // Runtime pauses always name `requestedBy: "runtime"` today, but a
            // pauseDetail that demands an `actionRequired` without naming a
            // requester is also runtime-initiated; only an explicit non-runtime
            // requester (or a cooperative pauseId) keeps the pause out.
            let runtime_requested = pause["requestedBy"] == "runtime"
                || (pause["requestedBy"].is_null() && pause["actionRequired"].is_string());
            if exhausted.is_empty() && runtime_requested && pause["pauseId"].is_null() {
                let mut r = row(Kind::Pause, swarm_id, swarm_id, at);
                r.reason = join_reason([
                    swarm["pauseReason"].as_str().map(str::to_string)
                        .or_else(|| pause["reason"].as_str().map(str::to_string)),
                    swarm["blockedReason"].as_str().map(str::to_string),
                    pause["hint"].as_str().map(str::to_string),
                ]);
                rows.push(r);
            }
        }

        // Stalls: a current lease with an unresolved escalation and no later
        // progress. An exhausted pause row for the same task suppresses this.
        // Completed/cancelled tasks are out of scope; when the fuller task.get
        // read names a status or lease, it must still match the current
        // swarm.get row, otherwise the lease facts are stale.
        for (task_id, t) in &unfinished {
            let Some(lease_id) = nonempty_id(&t["leaseId"]) else { continue };
            if exhausted.contains(task_id) { continue; }
            let Some(task) = e.task_get.get(&(swarm_id.to_string(), task_id.to_string())) else {
                incomplete.push(format!("{swarm_id}/{task_id}: task.get missing"));
                continue;
            };
            if nonempty_id(&task["task"]["taskId"]) != Some(*task_id)
                || nonempty_id(&task["task"]["swarmId"]) != Some(swarm_id) {
                incomplete.push(format!("{swarm_id}/{task_id}: mismatched task.get scope"));
                continue;
            }
            if nonempty_id(&task["task"]["status"]).is_some_and(|s| nonempty_id(&t["status"]) != Some(s))
                || nonempty_id(&task["task"]["leaseId"]).is_some_and(|l| Some(l) != Some(lease_id)) {
                incomplete.push(format!("{swarm_id}/{task_id}: stale task.get vs swarm.get"));
                continue;
            }
            let Some(leases) = task["leases"].as_array() else {
                incomplete.push(format!("{swarm_id}/{task_id}: task.get leases missing"));
                continue;
            };
            if let Some(l) = leases.iter().find(|l| stalled(l, lease_id, e.now_ms)) {
                let mut r = row(Kind::Stall, swarm_id, *task_id,
                    l["stalledEscalatedAtMs"].as_i64());
                r.reason = match l["lastProgressAtMs"].as_i64() {
                    Some(p) => format!("No progress since {p}"),
                    None => "No progress reported".into(),
                };
                rows.push(r);
            }
        }

        // Acceptance: only a settled delivery candidate needs a finish
        // preview at all. The definition, the acceptance states and the
        // preview must agree on every criterion for the same goal; a missing
        // or malformed state/preview criterion is incomplete coverage, never
        // silently dropped. `requiresUserConfirmation` only counts from the
        // current definition.
        if !needs_finish_preview(detail) { continue }
        let Some(preview) = e.finish_preview.get(swarm_id) else {
            incomplete.push(format!("{swarm_id}: swarm.finishPreview missing"));
            continue;
        };
        if nonempty_id(&preview["swarmId"]) != Some(swarm_id)
            || preview["goal"] != swarm["goal"] {
            incomplete.push(format!("{swarm_id}: mismatched finishPreview scope"));
            continue;
        }
        if detail["acceptanceStates"].is_array() == false
            && detail.get("acceptanceStates").is_some() {
            incomplete.push(format!("{swarm_id}: acceptanceStates malformed"));
        }
        if preview["acceptance"].is_array() == false && preview.get("acceptance").is_some() {
            incomplete.push(format!("{swarm_id}: finishPreview acceptance malformed"));
        }
        let defs: BTreeMap<&str, &Value> = swarm["acceptance"].as_array().map(|a| a.iter()
            .filter_map(|d| nonempty_id(&d["id"]).map(|id| (id, d))).collect())
            .unwrap_or_default();
        let states: BTreeMap<&str, &Value> = detail["acceptanceStates"].as_array()
            .map(|a| a.iter()
                .filter_map(|s| nonempty_id(&s["criterionId"]).map(|id| (id, s))).collect())
            .unwrap_or_default();
        let preview_rows: BTreeMap<&str, &Value> = preview["acceptance"].as_array()
            .map(|a| a.iter()
                .filter_map(|s| nonempty_id(&s["criterionId"]).map(|id| (id, s))).collect())
            .unwrap_or_default();
        for (criterion_id, def) in defs {
            let Some(state) = states.get(criterion_id) else {
                incomplete.push(format!(
                    "{swarm_id}/{criterion_id}: acceptance state missing"));
                continue;
            };
            let Some(pv) = preview_rows.get(criterion_id) else {
                incomplete.push(format!(
                    "{swarm_id}/{criterion_id}: finishPreview acceptance missing"));
                continue;
            };
            if state["status"] != pv["status"] {
                incomplete.push(format!(
                    "{swarm_id}/{criterion_id}: mismatched acceptance status"));
                continue;
            }
            let Some(status) = nonempty_id(&state["status"]) else {
                incomplete.push(format!(
                    "{swarm_id}/{criterion_id}: acceptance status missing"));
                continue;
            };
            let explicit = def["requiresUserConfirmation"].as_bool() == Some(true);
            if !needs_owner(preview, status, explicit) { continue; }
            let mut r = row(Kind::Acceptance, swarm_id, criterion_id,
                state["updatedAtMs"].as_i64());
            r.reason = format!("{} · {status}",
                def["text"].as_str().unwrap_or("criterion text unknown"));
            rows.push(r);
        }
    }
    Projection { rows: ordered(rows), incomplete }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn swarm_list(states: &[(&str, &str)]) -> Value {
        json!({"swarms": states.iter().map(|(id, state)| json!({
            "swarmId": id, "state": state, "goal": format!("goal-{id}"),
            "parentSwarmId": Value::Null, "spentCny": 0.0,
        })).collect::<Vec<_>>()})
    }

    fn get_of(swarm: Value, tasks: Vec<Value>, states: Vec<Value>) -> Value {
        json!({"swarm": swarm, "tasks": tasks, "acceptanceStates": states})
    }

    fn settled_preview(swarm_id: &str, goal: &str, acceptance: Vec<Value>) -> Value {
        json!({"swarmId": swarm_id, "state": "running", "goal": goal,
            "incompleteTasks": [], "pendingApprovalIds": [], "activeLeases": 0,
            "activeWriters": 0, "queuedIntegration": 0, "acceptance": acceptance})
    }

    fn keys(p: &Projection) -> Vec<(&str, Kind, &str)> {
        p.rows.iter().map(|r| (r.key.0.as_str(), r.key.1, r.key.2.as_str())).collect()
    }

    #[test]
    fn attention_order() {
        let items = vec![row(Kind::Pause,"b","b",Some(1)),
            row(Kind::Approval,"a","ap2",None), row(Kind::Approval,"b","ap1",Some(9)),
            row(Kind::Approval,"b","ap1",Some(9))];
        let items = ordered(items);
        assert_eq!(items.iter().map(|r| r.key.2.as_str()).collect::<Vec<_>>(), ["ap1","ap2","b"]);
    }

    #[test]
    fn attention_evidence() {
        let mut l=json!({"status":"active","leaseId":"L","expiresAtMs":80,
            "stalledEscalatedAtMs":20,"lastProgressAtMs":5});
        assert!(stalled(&l,"L",30));
        assert!(!stalled(&l,"new",30));
        assert!(!stalled(&l,"L",80));
        l["lastProgressAtMs"]=json!(21);
        assert!(!stalled(&l,"L",30));
        let p=json!({"state":"running","incompleteTasks":[],"activeLeases":0,
            "activeWriters":0,"queuedIntegration":0,"pendingApprovalIds":[]});
        assert!(!needs_owner(&p,"pending",false));
        assert!(needs_owner(&p,"pending",true));
        assert!(needs_owner(&p,"failed",false));
        assert!(!needs_owner(&Value::Null,"failed",true));
    }

    #[test]
    fn attention_projection() {
        // run-a: pending approval, a stalled lease, progress resumed on another
        // lease, routine review work and an unstarted dependent task.
        let run_a = get_of(
            json!({"swarmId":"run-a","state":"running","goal":"goal-run-a"}),
            vec![
                json!({"taskId":"t-lease","status":"in_progress","leaseId":"L1"}),
                json!({"taskId":"t-progress","status":"in_progress","leaseId":"L2"}),
                json!({"taskId":"t-review","status":"review"}),
                json!({"taskId":"t-dep","status":"pending","dependencies":["t-review"]}),
            ],
            vec![],
        );
        let pause_b = get_of(
            json!({"swarmId":"pause-b","state":"paused","goal":"goal-pause-b","maxAttempts":3,
                "pauseDetail":{"reason":"attempts_exhausted","requestedBy":"runtime",
                    "pauseId":Value::Null,"atMs":70,
                    "exhaustedTaskIds":["t-x","t-x","t-done"]}}),
            vec![
                json!({"taskId":"t-x","status":"paused","attempt":3,"maxAttempts":3,"leaseId":"L9"}),
                json!({"taskId":"t-done","status":"completed"}),
            ],
            vec![],
        );
        let infra_h = get_of(
            json!({"swarmId":"infra-h","state":"paused","goal":"goal-infra-h",
                "pauseReason":"upstream_unavailable","blockedReason":"model route down",
                "pauseDetail":{"reason":"upstream_unavailable","requestedBy":"runtime",
                    "pauseId":Value::Null,"atMs":75,"hint":"resume after routing"}}),
            vec![],
            vec![],
        );
        let cool_c = get_of(
            json!({"swarmId":"cool-c","state":"paused","goal":"goal-cool-c",
                "pauseDetail":{"reason":"operator_break","requestedBy":"lucas",
                    "pauseId":"p-1","atMs":60,"exhaustedTaskIds":[]}}),
            vec![],
            vec![],
        );
        let done_d = get_of(
            json!({"swarmId":"done-d","state":"running","goal":"goal-done-d",
                "acceptance":[
                    {"id":"c-1","text":"ships","requiresUserConfirmation":true},
                    {"id":"c-2","text":"docs","requiresUserConfirmation":false},
                    {"id":"c-3","text":"broken","requiresUserConfirmation":false},
                ]}),
            vec![],
            vec![
                json!({"criterionId":"c-1","status":"pending","updatedAtMs":80}),
                json!({"criterionId":"c-2","status":"pending","updatedAtMs":81}),
                json!({"criterionId":"c-3","status":"failed","updatedAtMs":82}),
            ],
        );
        let busy_g = get_of(
            json!({"swarmId":"busy-g","state":"running","goal":"goal-busy-g",
                "acceptance":[{"id":"c-9","text":"integrate","requiresUserConfirmation":true}]}),
            vec![json!({"taskId":"t-int","status":"completed"})],
            vec![json!({"criterionId":"c-9","status":"pending","updatedAtMs":90})],
        );
        let mut swarm_get = BTreeMap::new();
        swarm_get.insert("run-a".into(), run_a);
        swarm_get.insert("pause-b".into(), pause_b);
        swarm_get.insert("infra-h".into(), infra_h);
        swarm_get.insert("cool-c".into(), cool_c);
        swarm_get.insert("done-d".into(), done_d);
        swarm_get.insert("busy-g".into(), busy_g);
        // t-x also carries a stalled lease; the exhausted pause row suppresses it.
        let mut task_get = BTreeMap::new();
        task_get.insert(("run-a".into(), "t-lease".into()), json!({
            "task":{"taskId":"t-lease","swarmId":"run-a"},
            "leases":[{"leaseId":"L1","status":"active","expiresAtMs":1000,
                "lastProgressAtMs":10,"stalledEscalatedAtMs":50}]}));
        task_get.insert(("run-a".into(), "t-progress".into()), json!({
            "task":{"taskId":"t-progress","swarmId":"run-a"},
            "leases":[{"leaseId":"L2","status":"active","expiresAtMs":1000,
                "lastProgressAtMs":60,"stalledEscalatedAtMs":50}]}));
        task_get.insert(("pause-b".into(), "t-x".into()), json!({
            "task":{"taskId":"t-x","swarmId":"pause-b"},
            "leases":[{"leaseId":"L9","status":"active","expiresAtMs":1000,
                "lastProgressAtMs":10,"stalledEscalatedAtMs":50}]}));
        let mut finish_preview = BTreeMap::new();
        finish_preview.insert("run-a".into(), json!({"swarmId":"run-a","state":"running",
            "goal":"goal-run-a","incompleteTasks":[],"pendingApprovalIds":["ap-1"],
            "activeLeases":2,"activeWriters":0,"queuedIntegration":0,"acceptance":[]}));
        for (id, goal) in [("pause-b","goal-pause-b"),("infra-h","goal-infra-h"),("cool-c","goal-cool-c")] {
            finish_preview.insert(id.into(), json!({"swarmId":id,"state":"paused","goal":goal,
                "incompleteTasks":[],"pendingApprovalIds":[],"activeLeases":0,
                "activeWriters":0,"queuedIntegration":0,"acceptance":[]}));
        }
        finish_preview.insert("done-d".into(), settled_preview("done-d","goal-done-d", vec![
            json!({"criterionId":"c-1","status":"pending","updatedAtMs":80}),
            json!({"criterionId":"c-2","status":"pending","updatedAtMs":81}),
            json!({"criterionId":"c-3","status":"failed","updatedAtMs":82}),
        ]));
        finish_preview.insert("busy-g".into(), json!({"swarmId":"busy-g","state":"running",
            "goal":"goal-busy-g","incompleteTasks":[],"pendingApprovalIds":[],
            "activeLeases":0,"activeWriters":0,"queuedIntegration":1,"acceptance":[
                {"criterionId":"c-9","status":"pending","updatedAtMs":90}]}));
        let p = project(&Evidence {
            now_ms: 100,
            swarms: swarm_list(&[
                ("run-a","running"),("pause-b","paused"),("infra-h","paused"),
                ("cool-c","paused"),("done-d","running"),("busy-g","running"),
                ("req-e","pause_requested"),("dead-f","cancelled"),
            ]),
            approvals: Some(json!({"approvals":[
                {"swarmId":"run-a","approvalId":"ap-1","status":"pending","kind":"read",
                    "createdAtMs":5,"subject":{"decisionBrief":{"scope":"read:/tmp"}}},
                {"swarmId":"dead-f","approvalId":"ap-dead","status":"pending","kind":"write",
                    "createdAtMs":6,"subject":{"decisionBrief":{"scope":"write:/x"}}},
            ]})),
            swarm_get,
            task_get,
            finish_preview,
        });
        assert_eq!(keys(&p), [
            ("run-a",Kind::Approval,"ap-1"),
            ("pause-b",Kind::Pause,"t-x"),
            ("infra-h",Kind::Pause,"infra-h"),
            ("run-a",Kind::Stall,"t-lease"),
            ("done-d",Kind::Acceptance,"c-1"),
            ("done-d",Kind::Acceptance,"c-3"),
        ]);
        let approval = &p.rows[0];
        assert_eq!(approval.at, Some(5));
        assert!(approval.reason.contains("read") && approval.reason.contains("read:/tmp"));
        let pause = &p.rows[1];
        assert_eq!(pause.at, Some(70));
        assert!(pause.reason.contains("3/3"));
        let project_pause = &p.rows[2];
        assert_eq!(project_pause.at, Some(75));
        assert!(project_pause.reason.contains("upstream_unavailable"));
        assert!(project_pause.reason.contains("model route down"));
        assert!(project_pause.reason.contains("resume after routing"));
        let stall = &p.rows[3];
        assert_eq!(stall.at, Some(50));
        assert!(stall.reason.contains("10"));
        // Routine work, cooperative/user pauses, cooldowns, integrating delivery,
        // unconfirmed pending criteria and terminal projects produce no rows.
        assert!(!p.incomplete.iter().any(|i| i.contains("dead-f") || i.contains("cool-c")));
        assert!(p.incomplete.iter().any(|i| i.contains("req-e")));
        assert!(!p.incomplete.iter().any(|i| i.contains("approval.list")));
    }

    #[test]
    fn attention_finish_preview_required_only_for_candidates() {
        // Only a running project with no unfinished tasks and at least one
        // acceptance criterion needs a swarm.finishPreview read; paused
        // projects and projects with ordinary work in flight never require
        // it. Exported for the Task 4 background read cache.
        let settled = get_of(
            json!({"swarmId":"set-s","state":"running","goal":"goal-set-s",
                "acceptance":[{"id":"c-1","text":"ships","requiresUserConfirmation":true}]}),
            vec![],
            vec![json!({"criterionId":"c-1","status":"pending","updatedAtMs":80})],
        );
        assert!(needs_finish_preview(&settled));
        let paused = get_of(
            json!({"swarmId":"pa-s","state":"paused","goal":"goal-pa-s",
                "acceptance":[{"id":"c-1","text":"ships","requiresUserConfirmation":true}]}),
            vec![],
            vec![],
        );
        assert!(!needs_finish_preview(&paused));
        let busy = get_of(
            json!({"swarmId":"busy-s","state":"running","goal":"goal-busy-s",
                "acceptance":[{"id":"c-1","text":"ships","requiresUserConfirmation":true}]}),
            vec![json!({"taskId":"t-1","status":"in_progress"})],
            vec![],
        );
        assert!(!needs_finish_preview(&busy));
        let no_criteria = get_of(
            json!({"swarmId":"none-s","state":"running","goal":"goal-none-s"}),
            vec![],
            vec![],
        );
        assert!(!needs_finish_preview(&no_criteria));
        // Missing or malformed swarm.get payloads cannot promise a settled
        // delivery, so no preview is queued for them.
        assert!(!needs_finish_preview(&json!({"swarm":{"swarmId":"x","state":"running"},"tasks":"nope"})));
        assert!(!needs_finish_preview(&Value::Null));

        // Projection: a paused project and a busy project without previews
        // produce no incomplete coverage; a settled candidate without a
        // preview does.
        let mut swarm_get = BTreeMap::new();
        swarm_get.insert("set-s".into(), settled);
        swarm_get.insert("pa-s".into(), paused);
        swarm_get.insert("busy-s".into(), busy);
        let p = project(&Evidence {
            now_ms: 100,
            swarms: swarm_list(&[("set-s","running"),("pa-s","paused"),("busy-s","running")]),
            approvals: Some(json!({"approvals":[]})),
            swarm_get,
            task_get: BTreeMap::new(),
            finish_preview: BTreeMap::new(),
        });
        let notes = p.incomplete.join("\n");
        assert!(notes.contains("set-s: swarm.finishPreview missing"), "{notes}");
        assert!(!notes.contains("pa-s"), "{notes}");
        assert!(!notes.contains("busy-s"), "{notes}");
    }

    #[test]
    fn attention_acceptance_gaps_flagged_incomplete() {
        // Every criterion in the current definition must appear in both the
        // acceptance states and the finish preview with matching status;
        // a missing state, a missing preview row, an empty status or a
        // malformed container is incomplete coverage, never a silent drop.
        let gap = get_of(
            json!({"swarmId":"gap-s","state":"running","goal":"goal-gap-s",
                "acceptance":[
                    {"id":"c-ok","text":"fine","requiresUserConfirmation":true},
                    {"id":"c-nostate","text":"no state","requiresUserConfirmation":true},
                    {"id":"c-nopreview","text":"no preview","requiresUserConfirmation":true},
                    {"id":"c-badstatus","text":"bad status","requiresUserConfirmation":true},
                    {"id":"c-mismatch","text":"mismatch","requiresUserConfirmation":true},
                ]}),
            vec![],
            vec![
                json!({"criterionId":"c-ok","status":"pending","updatedAtMs":80}),
                json!({"criterionId":"c-nopreview","status":"pending","updatedAtMs":81}),
                json!({"criterionId":"c-badstatus","status":"","updatedAtMs":82}),
                json!({"criterionId":"c-mismatch","status":"failed","updatedAtMs":83}),
            ],
        );
        let mut swarm_get = BTreeMap::new();
        swarm_get.insert("gap-s".into(), gap);
        let mut finish_preview = BTreeMap::new();
        finish_preview.insert("gap-s".into(), settled_preview("gap-s","goal-gap-s", vec![
            json!({"criterionId":"c-ok","status":"pending","updatedAtMs":80}),
            json!({"criterionId":"c-nostate","status":"pending","updatedAtMs":84}),
            json!({"criterionId":"c-badstatus","status":"","updatedAtMs":82}),
            json!({"criterionId":"c-mismatch","status":"pending","updatedAtMs":83}),
        ]));
        let p = project(&Evidence {
            now_ms: 100,
            swarms: swarm_list(&[("gap-s","running")]),
            approvals: Some(json!({"approvals":[]})),
            swarm_get,
            task_get: BTreeMap::new(),
            finish_preview,
        });
        // Only the fully agreed pending+explicit criterion reaches the queue.
        assert_eq!(keys(&p), [("gap-s",Kind::Acceptance,"c-ok")]);
        let notes = p.incomplete.join("\n");
        assert!(notes.contains("gap-s/c-nostate") && notes.contains("acceptance state missing"), "{notes}");
        assert!(notes.contains("gap-s/c-nopreview") && notes.contains("finishPreview acceptance missing"), "{notes}");
        assert!(notes.contains("gap-s/c-badstatus") && notes.contains("acceptance status missing"), "{notes}");
        assert!(notes.contains("gap-s/c-mismatch: mismatched acceptance status"), "{notes}");
    }

    #[test]
    fn attention_incomplete_and_mismatched_scope() {
        let run_a = get_of(
            json!({"swarmId":"run-a","state":"running","goal":"goal-run-a",
                "acceptance":[{"id":"c-1","text":"ships","requiresUserConfirmation":true}]}),
            vec![json!({"taskId":"t-lease","status":"in_progress","leaseId":"L1"})],
            vec![json!({"criterionId":"c-1","status":"pending","updatedAtMs":80})],
        );
        // A settled delivery candidate whose finish preview names another
        // goal is rejected by scope.
        let acc_b = get_of(
            json!({"swarmId":"acc-b","state":"running","goal":"goal-acc-b",
                "acceptance":[{"id":"c-2","text":"ships","requiresUserConfirmation":true}]}),
            vec![],
            vec![json!({"criterionId":"c-2","status":"pending","updatedAtMs":85})],
        );
        let wrong_goal = settled_preview("acc-b","other-goal",
            vec![json!({"criterionId":"c-2","status":"pending","updatedAtMs":85})]);
        let mut swarm_get = BTreeMap::new();
        swarm_get.insert("run-a".into(), run_a);
        swarm_get.insert("acc-b".into(), acc_b);
        // Stale lease facts: task.get claims a different swarm and task.
        let mut task_get = BTreeMap::new();
        task_get.insert(("run-a".into(), "t-lease".into()), json!({
            "task":{"taskId":"t-lease","swarmId":"someone-else"},
            "leases":[{"leaseId":"L1","status":"active","expiresAtMs":1000,
                "lastProgressAtMs":10,"stalledEscalatedAtMs":50}]}));
        let mut finish_preview = BTreeMap::new();
        finish_preview.insert("acc-b".into(), wrong_goal);
        // Missing approval.list and a malformed approval never become rows.
        let p = project(&Evidence {
            now_ms: 100,
            swarms: swarm_list(&[("run-a","running"),("acc-b","running")]),
            approvals: Some(json!({"approvals":[
                {"swarmId":"run-a","approvalId":"","status":"pending"},
                {"swarmId":"ghost","approvalId":"ap-g","status":"pending"},
            ]})),
            swarm_get,
            task_get,
            finish_preview,
        });
        assert!(p.rows.is_empty());
        let notes = p.incomplete.join("\n");
        // Malformed and unknown-scope approvals never create empty keys or rows.
        assert!(notes.contains("approvalId") || notes.contains("approval without"), "{notes}");
        assert!(notes.contains("unknown swarm ghost"), "{notes}");
        // The lease facts were rejected by scope; run-a still has ordinary
        // work in flight, so it never needed a finish preview.
        assert!(notes.contains("run-a/t-lease"), "{notes}");
        assert!(!notes.contains("run-a: swarm.finishPreview"), "{notes}");
        assert!(notes.contains("acc-b: mismatched finishPreview"), "{notes}");
        assert!(!notes.contains("swarm.get missing"), "{notes}");
    }

    #[test]
    fn attention_stale_task_get_never_stalls() {
        // run-a finished t-done (its old lease facts are still active in
        // task.get) and still leases t-now, but t-now's fuller task.get read
        // names a different status than the current swarm.get row.
        let run_a = get_of(
            json!({"swarmId":"run-a","state":"running","goal":"goal-run-a"}),
            vec![
                json!({"taskId":"t-done","status":"completed","leaseId":"L9"}),
                json!({"taskId":"t-now","status":"in_progress","leaseId":"L1"}),
            ],
            vec![],
        );
        let mut swarm_get = BTreeMap::new();
        swarm_get.insert("run-a".into(), run_a);
        // Stale active stalled lease on an already completed task.
        let mut task_get = BTreeMap::new();
        task_get.insert(("run-a".into(), "t-done".into()), json!({
            "task":{"taskId":"t-done","swarmId":"run-a"},
            "leases":[{"leaseId":"L9","status":"active","expiresAtMs":1000,
                "lastProgressAtMs":10,"stalledEscalatedAtMs":50}]}));
        // Current lease id, but the task.get status no longer matches swarm.get.
        task_get.insert(("run-a".into(), "t-now".into()), json!({
            "task":{"taskId":"t-now","swarmId":"run-a","status":"review","leaseId":"L1"},
            "leases":[{"leaseId":"L1","status":"active","expiresAtMs":1000,
                "lastProgressAtMs":10,"stalledEscalatedAtMs":50}]}));
        let mut finish_preview = BTreeMap::new();
        finish_preview.insert("run-a".into(), json!({"swarmId":"run-a","state":"running",
            "goal":"goal-run-a","incompleteTasks":["t-now"],"pendingApprovalIds":[],
            "activeLeases":1,"activeWriters":0,"queuedIntegration":0,"acceptance":[]}));
        let p = project(&Evidence {
            now_ms: 100,
            swarms: swarm_list(&[("run-a","running")]),
            approvals: Some(json!({"approvals":[]})),
            swarm_get,
            task_get,
            finish_preview,
        });
        assert!(p.rows.is_empty());
        let notes = p.incomplete.join("\n");
        assert!(notes.contains("run-a/t-now: stale task.get vs swarm.get"), "{notes}");
        // A resolved task is out of scope entirely: its stale lease is not
        // flagged and never becomes a stall row.
        assert!(!notes.contains("t-done"), "{notes}");
    }

    #[test]
    fn attention_action_required_pause_without_requester() {
        // Runtime pauseDetail that demands an actionRequired without naming a
        // requester is still a runtime pause; a missing approval kind is
        // labelled instead of dropped.
        let act = get_of(
            json!({"swarmId":"act-c","state":"paused","goal":"goal-act-c",
                "pauseDetail":{"reason":"worker_unreachable","actionRequired":"task.retry","atMs":65}}),
            vec![],
            vec![],
        );
        let mut swarm_get = BTreeMap::new();
        swarm_get.insert("act-c".into(), act);
        let mut finish_preview = BTreeMap::new();
        finish_preview.insert("act-c".into(), json!({"swarmId":"act-c","state":"paused",
            "goal":"goal-act-c","incompleteTasks":[],"pendingApprovalIds":[],"activeLeases":0,
            "activeWriters":0,"queuedIntegration":0,"acceptance":[]}));
        let p = project(&Evidence {
            now_ms: 100,
            swarms: swarm_list(&[("act-c","paused")]),
            approvals: Some(json!({"approvals":[
                {"swarmId":"act-c","approvalId":"ap-k","status":"pending",
                    "createdAtMs":7,"subject":{"decisionBrief":{}}},
            ]})),
            swarm_get,
            task_get: BTreeMap::new(),
            finish_preview,
        });
        assert_eq!(keys(&p), [
            ("act-c",Kind::Approval,"ap-k"),
            ("act-c",Kind::Pause,"act-c"),
        ]);
        assert!(p.rows[0].reason.contains("kind unknown"), "{}", p.rows[0].reason);
        assert!(p.rows[0].reason.contains("scope unknown"), "{}", p.rows[0].reason);
        assert_eq!(p.rows[1].at, Some(65));
        assert!(p.incomplete.is_empty());
    }

    #[test]
    fn attention_missing_reads_flagged_incomplete() {
        // Global approval.list not fetched yet: approvals cannot be checked.
        let p = project(&Evidence {
            now_ms: 100,
            swarms: swarm_list(&[("run-a","running")]),
            approvals: None,
            swarm_get: BTreeMap::new(),
            task_get: BTreeMap::new(),
            finish_preview: BTreeMap::new(),
        });
        assert!(p.rows.is_empty());
        assert!(p.incomplete.iter().any(|i| i.contains("approval.list unavailable")));
        // Without swarm.get nothing else can be checked for the project.
        assert!(p.incomplete.iter().any(|i| i.contains("run-a: swarm.get missing")));
        assert_eq!(p.incomplete.len(), 2);
    }
}
