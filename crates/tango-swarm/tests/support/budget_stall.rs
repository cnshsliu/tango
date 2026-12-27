mod common;
use common::{wait_until, TestRoot};
use serde_json::json;
use std::time::Duration;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::protocol::ErrorCode;

fn kinds(c: &Client, swarm_id: &str) -> Vec<String> {
    c.request("audit.query", json!({ "swarmId": swarm_id, "limit": 1000 }))
        .unwrap()["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn task_hard_budget_caps_cost_pauses_lease_and_resumes_after_adjustment() {
    let t = TestRoot::new("task-budget");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "budgeted delivery",
                "autonomy": "guarded",
                "budgetCny": 50,
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member_id = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "worker",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "bounded task",
                "requiredCapabilities": ["code"],
                "budgetCny": 5,
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let task = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(task["task"]["status"], "assigned");
    assert_eq!(task["task"]["budgetCny"], 5.0);
    assert_eq!(task["task"]["spentCny"], 0.0);
    let first_lease = task["leases"][0]["leaseId"].as_str().unwrap().to_string();

    // Within the task cap succeeds and lands in the single CNY ledger.
    let charged = c
        .request(
            "cost.record",
            json!({ "swarmId": swarm_id, "taskId": task_id, "amountCny": 3, "memberId": member_id }),
        )
        .unwrap();
    assert_eq!(charged["taskSpentCny"], 3.0);
    assert_eq!(charged["taskBudgetCny"], 5.0);

    // Crossing the task budget is rejected even though the team budget has ample room.
    let over = c
        .request(
            "cost.record",
            json!({ "swarmId": swarm_id, "taskId": task_id, "amountCny": 2.5 }),
        )
        .unwrap_err();
    assert_eq!(over.code, ErrorCode::Conflict);
    let status = c
        .request("budget.status", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(status["spentCny"], 3.0);
    let task_status = status["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["taskId"] == task_id.as_str())
        .unwrap();
    assert_eq!(task_status["budgetCny"], 5.0);
    assert_eq!(task_status["spentCny"], 3.0);
    assert_eq!(task_status["remainingCny"], 2.0);

    // Reaching exactly the cap pauses the task, fences the lease and frees the member.
    let reached = c
        .request(
            "cost.record",
            json!({ "swarmId": swarm_id, "taskId": task_id, "amountCny": 2 }),
        )
        .unwrap();
    assert_eq!(reached["taskSpentCny"], 5.0);
    let paused = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(paused["task"]["status"], "paused");
    let first = paused["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["leaseId"] == first_lease.as_str())
        .unwrap();
    assert_eq!(first["status"], "revoked");
    let member = c
        .request("swarm.get", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(member["members"][0]["status"], "idle");

    // Team budget is still usable for another task.
    let other_task = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "unbounded sibling",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let sibling = c
        .request(
            "cost.record",
            json!({ "swarmId": swarm_id, "taskId": other_task, "amountCny": 10 }),
        )
        .unwrap();
    assert_eq!(sibling["taskSpentCny"], 10.0);
    // Finish the sibling so the member is idle again for the resumed task.
    let sibling_detail = c
        .request("task.get", json!({ "taskId": other_task }))
        .unwrap();
    let sibling_lease = sibling_detail["task"]["leaseId"]
        .as_str()
        .unwrap()
        .to_string();
    let sibling_token = sibling_detail["leases"][0]["fencingToken"]
        .as_i64()
        .unwrap();
    c.request(
        "deliverable.add",
        json!({
            "taskId": other_task,
            "leaseId": sibling_lease,
            "fencingToken": sibling_token,
            "kind": "patch",
            "summary": "sibling done",
            "evidence": {"tests": "pass"},
        }),
    )
    .unwrap();
    c.request(
        "task.complete",
        json!({ "leaseId": sibling_lease, "fencingToken": sibling_token }),
    )
    .unwrap();

    // Lowering below spent is refused; raising above spent resumes the paused task.
    let lower = c
        .request(
            "task.setBudget",
            json!({ "taskId": task_id, "budgetCny": 4 }),
        )
        .unwrap_err();
    assert_eq!(lower.code, ErrorCode::Conflict);
    let raised = c
        .request(
            "task.setBudget",
            json!({ "taskId": task_id, "budgetCny": 10, "reason": "approved extra work" }),
        )
        .unwrap();
    assert_eq!(raised["budgetCny"], 10.0);
    assert_eq!(raised["resumed"], true);
    let resumed = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(resumed["task"]["status"], "assigned");
    assert_eq!(resumed["task"]["attempt"], 2);
    let second_lease = resumed["task"]["leaseId"].as_str().unwrap().to_string();
    let newer = resumed["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["leaseId"] == second_lease.as_str())
        .unwrap();
    let old_token = first["fencingToken"].as_i64().unwrap();
    let new_token = newer["fencingToken"].as_i64().unwrap();
    assert!(
        new_token > old_token,
        "resumed task uses a higher fencing token"
    );
    // The revoked lease is fenced out.
    let stale = c
        .request(
            "task.progress",
            json!({ "leaseId": first_lease, "fencingToken": old_token, "stage": "progress" }),
        )
        .unwrap_err();
    assert_eq!(stale.code, ErrorCode::Conflict);

    let audit_kinds = kinds(&c, &swarm_id);
    assert!(audit_kinds.iter().any(|k| k == "task.budget_exhausted"));
    assert!(audit_kinds.iter().any(|k| k == "task.budget_changed"));
}

#[test]
fn infeasible_capabilities_and_heartbeat_live_stalls_are_reported_and_escalated() {
    let t = TestRoot::new("budget-stall");
    let root = SwarmRoot::at(&t.path);
    let mut cfg = SwarmConfig::default();
    cfg.stall_timeout_ms = 150;
    let _srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "stall watch", "autonomy": "guarded", "budgetCny": 20 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "member.add",
        json!({
            "swarmId": swarm_id,
            "role": "implementer",
            "name": "worker",
            "capabilities": ["code"],
        }),
    )
    .unwrap();

    // No member holds the required capability: report infeasible, never widen grants.
    let impossible = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "needs deploy",
                "requiredCapabilities": ["deploy-prod"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let impossible_task = c
        .request("task.get", json!({ "taskId": impossible }))
        .unwrap();
    assert_eq!(impossible_task["task"]["status"], "ready");
    assert_eq!(
        impossible_task["task"]["assigneeMemberId"],
        serde_json::Value::Null
    );
    let waiting = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "taskId": impossible, "kind": "task.infeasible" }),
        )
        .unwrap();
    assert_eq!(waiting["events"].as_array().unwrap().len(), 1);
    let payload = &waiting["events"][0]["payload"];
    assert_eq!(payload["reason"], "missing_required_capabilities");
    assert_eq!(payload["missingCapabilities"], json!(["deploy-prod"]));
    let grant_check = c
        .request("swarm.get", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(grant_check["members"][0]["capabilities"], json!(["code"]));

    // A real task gets a lease, then stays leaky-alive via renewals without any progress.
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "slow work",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(detail["task"]["status"], "assigned");
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    c.request(
        "lease.renew",
        json!({ "leaseId": lease_id, "fencingToken": token, "ttlMs": 5000 }),
    )
    .unwrap();
    assert!(wait_until(
        || kinds(&c, &swarm_id).iter().any(|k| k == "task.stalled"),
        Duration::from_secs(5),
    ));
    assert!(kinds(&c, &swarm_id)
        .iter()
        .any(|k| k == "member.heartbeat_lost"));
    let first_stall = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "taskId": task_id, "kind": "task.stalled" }),
        )
        .unwrap();
    let stall_payload = &first_stall["events"][0]["payload"];
    assert_eq!(stall_payload["escalated"], false);
    assert!(stall_payload["stalledForMs"].as_i64().unwrap() >= 150);
    // Renewal alone does not fabricate progress.
    let during = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(during["task"]["status"], "assigned");

    assert!(wait_until(
        || kinds(&c, &swarm_id)
            .iter()
            .any(|k| k == "task.stalled_escalated"),
        Duration::from_secs(5),
    ));
    let escalated = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "taskId": task_id, "kind": "task.stalled_escalated" }),
        )
        .unwrap();
    assert_eq!(escalated["events"][0]["payload"]["escalated"], true);
    assert!(escalated["events"][0]["payload"]["suggestedActions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a == "task.takeover"));

    // Real stage progress resets the stall markers and clock.
    c.request(
        "task.progress",
        json!({
            "leaseId": lease_id,
            "fencingToken": token,
            "stage": "progress",
            "message": "making progress",
        }),
    )
    .unwrap();
    let after_progress = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let lease = after_progress["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["leaseId"] == lease_id.as_str())
        .unwrap();
    assert!(lease["lastProgressAtMs"].as_i64().unwrap() > 0);
    assert!(lease["stalledNotifiedAtMs"].is_null());
    assert!(lease["stalledEscalatedAtMs"].is_null());
}
