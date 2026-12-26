mod common;
use common::TestRoot;
use serde_json::{json, Value};
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::protocol::ErrorCode;

fn fail_current(c: &Client, task_id: &str, reason: &str) -> Value {
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["leaseId"] == lease_id.as_str())
        .unwrap()["fencingToken"]
        .as_i64()
        .unwrap();
    c.request(
        "task.fail",
        json!({ "leaseId": lease_id, "fencingToken": token, "reason": reason }),
    )
    .unwrap()
}

#[test]
fn attempt_caps_can_only_be_raised_by_users_and_history_is_preserved() {
    let t = TestRoot::new("attempt-caps");
    let root = SwarmRoot::at(&t.path);
    let mut cfg = SwarmConfig::default();
    cfg.stall_timeout_ms = 600_000;
    let _srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "attempt limits",
                "autonomy": "autonomous",
                "budgetCny": 50,
                "maxAttempts": 2,
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let mut members = Vec::new();
    for name in ["m1", "m2"] {
        members.push(
            c.request(
                "member.add",
                json!({
                    "swarmId": swarm_id,
                    "role": "implementer",
                    "name": name,
                    "capabilities": ["code"],
                }),
            )
            .unwrap()["memberId"]
            .as_str()
            .unwrap()
            .to_string(),
        );
    }
    let task_a = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "lower cap task",
                "requiredCapabilities": ["code"],
                "maxAttempts": 1,
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_b = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "inherited cap task",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();

    // Task A stops at its own lower cap even though the Swarm cap and budget still allow more.
    let failed_a = fail_current(&c, &task_a, "first failure");
    assert_eq!(failed_a["status"], "paused");
    assert_eq!(failed_a["exhausted"], true);
    let detail_a = c.request("task.get", json!({ "taskId": task_a })).unwrap();
    assert_eq!(detail_a["task"]["attempt"], 1);
    assert_eq!(detail_a["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(detail_a["attempts"][0]["result"], "failed");
    assert_eq!(detail_a["task"]["maxAttempts"], 1);
    let token_a = detail_a["leases"][0]["fencingToken"].as_i64().unwrap();

    // Agents/Coordinators cannot raise caps through the tool surface.
    let session = c
        .request(
            "member.session.create",
            json!({ "swarmId": swarm_id, "memberId": members[0], "ttlMs": 60_000 }),
        )
        .unwrap();
    for action in ["task.setMaxAttempts", "swarm.setMaxAttempts"] {
        let denied = c
            .request(
                "agent.call",
                json!({
                    "memberSessionToken": session["token"],
                    "swarmId": swarm_id,
                    "memberId": members[0],
                    "action": action,
                    "params": {"taskId": task_a, "swarmId": swarm_id, "maxAttempts": 9},
                }),
            )
            .unwrap_err();
        assert_eq!(denied.code, ErrorCode::Forbidden);
    }
    let unchanged = c.request("task.get", json!({ "taskId": task_a })).unwrap();
    assert_eq!(unchanged["task"]["maxAttempts"], 1);
    let swarm_before = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(swarm_before["swarm"]["maxAttempts"], 2);

    // Exceeding the Swarm cap via task override is rejected; a valid user raise resumes it.
    let over = c
        .request(
            "task.setMaxAttempts",
            json!({ "taskId": task_a, "maxAttempts": 3 }),
        )
        .unwrap_err();
    assert_eq!(over.code, ErrorCode::Conflict);
    let raised_a = c
        .request(
            "task.setMaxAttempts",
            json!({
                "taskId": task_a,
                "maxAttempts": 2,
                "changedBy": "user",
                "reason": "approved one more try"
            }),
        )
        .unwrap();
    assert_eq!(raised_a["beforeMaxAttempts"], 1);
    assert_eq!(raised_a["maxAttempts"], 2);
    assert_eq!(raised_a["resumed"], true);
    let resumed_a = c.request("task.get", json!({ "taskId": task_a })).unwrap();
    assert_eq!(resumed_a["task"]["status"], "assigned");
    assert_eq!(resumed_a["task"]["attempt"], 2);
    let attempts_a = resumed_a["attempts"].as_array().unwrap();
    assert_eq!(attempts_a.len(), 2, "historical attempt stays, new attempt appended");
    assert_eq!(attempts_a[0]["attempt"], 1);
    assert_eq!(attempts_a[0]["result"], "failed");
    assert_eq!(attempts_a[1]["attempt"], 2);
    let token_a2 = resumed_a["leases"].as_array().unwrap().iter()
        .find(|l| l["leaseId"] == resumed_a["task"]["leaseId"])
        .unwrap()["fencingToken"].as_i64().unwrap();
    assert!(token_a2 > token_a);

    // Task B has no override, so it inherits the Swarm cap of 2 and stops after two failures.
    let first_b = fail_current(&c, &task_b, "network-like failure 1");
    assert_eq!(first_b["status"], "rework");
    let retried_b = c.request("task.get", json!({ "taskId": task_b })).unwrap();
    assert_eq!(retried_b["task"]["attempt"], 2);
    assert_eq!(retried_b["task"]["status"], "assigned");
    let second_b = fail_current(&c, &task_b, "different failure 2");
    assert_eq!(second_b["status"], "paused");
    assert_eq!(second_b["exhausted"], true);

    // Lowering the Swarm cap below an existing task override is refused.
    let lower = c
        .request(
            "swarm.setMaxAttempts",
            json!({ "swarmId": swarm_id, "maxAttempts": 1 }),
        )
        .unwrap_err();
    assert_eq!(lower.code, ErrorCode::Conflict);

    // Raising the Swarm cap resumes only inherited-cap exhausted tasks with a new attempt.
    let raised_swarm = c
        .request(
            "swarm.setMaxAttempts",
            json!({
                "swarmId": swarm_id,
                "maxAttempts": 3,
                "changedBy": "user",
                "reason": "retry budget approved"
            }),
        )
        .unwrap();
    assert_eq!(raised_swarm["beforeMaxAttempts"], 2);
    assert_eq!(raised_swarm["maxAttempts"], 3);
    let resumed_ids: Vec<&str> = raised_swarm["resumedTasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["taskId"].as_str().unwrap())
        .collect();
    assert_eq!(resumed_ids, vec![task_b.as_str()]);
    let resumed_b = c.request("task.get", json!({ "taskId": task_b })).unwrap();
    assert_eq!(resumed_b["task"]["status"], "assigned");
    assert_eq!(resumed_b["task"]["attempt"], 3);
    let attempts_b = resumed_b["attempts"].as_array().unwrap();
    assert_eq!(attempts_b.len(), 3);
    assert_eq!(attempts_b[0]["result"], "failed");
    assert_eq!(attempts_b[1]["result"], "failed");
    assert_eq!(attempts_b[2]["attempt"], 3);
    // Task A's explicit cap is still 2, so its current attempt remains inside the cap.
    let still_a = c.request("task.get", json!({ "taskId": task_a })).unwrap();
    assert_eq!(still_a["task"]["maxAttempts"], 2);

    let audit = c
        .request(
            "audit.query",
            json!({
                "swarmId": swarm_id,
                "kinds": ["task.attempts_exhausted", "task.attempts_changed", "swarm.attempts_changed"],
                "limit": 100
            }),
        )
        .unwrap();
    let kinds: Vec<&str> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"task.attempts_exhausted"));
    assert!(kinds.contains(&"task.attempts_changed"));
    assert!(kinds.contains(&"swarm.attempts_changed"));
    let _: Value = json!({"members": members});
}
