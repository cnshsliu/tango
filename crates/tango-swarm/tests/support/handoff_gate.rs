mod common;
use common::TestRoot;
use serde_json::json;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::protocol::ErrorCode;

#[test]
fn handoff_packages_are_structured_versioned_and_gate_takeover_until_latest_ack() {
    let t = TestRoot::new("handoff-gate");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "handoff delivery",
                "autonomy": "guarded",
                "budgetCny": 20,
                "acceptance": [{"id": "a1", "text": "done"}],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let m1 = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "m1",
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
                "title": "handoff task",
                "description": "finish the module",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(detail["task"]["assigneeMemberId"], m1);
    let m2 = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "m2",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let old_lease = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let old_token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_id,
            "leaseId": old_lease,
            "fencingToken": old_token,
            "kind": "patch",
            "summary": "partial work",
            "evidence": {"tests": "partial"},
        }),
    )
    .unwrap();

    let bad_package = c
        .request(
            "handoff.create",
            json!({
                "taskId": task_id,
                "fromMemberId": m1,
                "toMemberId": m2,
                "package": "just a string",
            }),
        )
        .unwrap_err();
    assert_eq!(bad_package.code, ErrorCode::InvalidRequest);

    let created = c
        .request(
            "handoff.create",
            json!({
                "taskId": task_id,
                "fromMemberId": m1,
                "toMemberId": m2,
                "package": {"goal": "resume implementation", "remaining": ["add tests"]},
            }),
        )
        .unwrap();
    assert_eq!(created["version"], 1);
    let handoffs = c.request("handoff.list", json!({ "taskId": task_id })).unwrap();
    let pkg = &handoffs["handoffs"][0]["package"];
    assert_eq!(pkg["goal"], "resume implementation");
    assert_eq!(pkg["remaining"], json!(["add tests"]));
    assert_eq!(pkg["task"]["taskId"], task_id);
    assert_eq!(pkg["task"]["title"], "handoff task");
    assert_eq!(pkg["deliverables"].as_array().unwrap().len(), 1);
    assert_eq!(pkg["deliverables"][0]["summary"], "partial work");
    assert!(pkg["attempts"].is_array());
    assert_eq!(pkg["acceptance"]["states"].as_array().unwrap().len(), 1);
    assert!(pkg["validation"].is_object());
    assert_eq!(pkg["authorizationScopeReference"]["memberId"], m2);
    assert_eq!(pkg["authorizationScopeReference"]["capabilities"], json!(["code"]));
    assert_eq!(pkg["handoff"]["version"], 1);
    assert!(!pkg.to_string().contains("allowedDirs"));
    assert!(!pkg.to_string().contains("allowedTools"));

    // Handoff unacknowledged => lease cannot move.
    let blocked = c
        .request(
            "task.takeover",
            json!({ "taskId": task_id, "toMemberId": m2, "authorizedBy": "user" }),
        )
        .unwrap_err();
    assert_eq!(blocked.code, ErrorCode::Conflict);
    assert!(
        blocked.message.contains("acknowledged"),
        "unexpected takeover rejection: {blocked:?}"
    );
    let still_old = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(still_old["task"]["leaseId"], old_lease);

    // Publishing v2 requires acknowledging the latest version; v1 is immutable.
    let second = c
        .request(
            "handoff.create",
            json!({
                "taskId": task_id,
                "fromMemberId": m1,
                "toMemberId": m2,
                "package": {"goal": "resume v2"},
            }),
        )
        .unwrap();
    assert_eq!(second["version"], 2);
    let stale_ack = c
        .request(
            "handoff.acknowledge",
            json!({ "handoffId": created["handoffId"], "memberId": m2 }),
        )
        .unwrap_err();
    assert_eq!(stale_ack.code, ErrorCode::Conflict);
    c.request(
        "handoff.acknowledge",
        json!({ "handoffId": second["handoffId"], "memberId": m2 }),
    )
    .unwrap();
    let handoffs = c.request("handoff.list", json!({ "taskId": task_id })).unwrap();
    assert_eq!(handoffs["handoffs"][0]["package"]["goal"], "resume implementation");
    assert_eq!(handoffs["handoffs"][1]["package"]["goal"], "resume v2");
    assert_eq!(handoffs["handoffs"][0]["version"], 1);

    // Now takeover succeeds with a strictly higher fencing token and the old writer is fenced.
    let taken = c
        .request(
            "task.takeover",
            json!({ "taskId": task_id, "toMemberId": m2, "authorizedBy": "user" }),
        )
        .unwrap();
    let new_lease = taken["leaseId"].as_str().unwrap().to_string();
    assert_ne!(new_lease, old_lease);
    let new_token = taken["fencingToken"].as_i64().unwrap();
    assert!(new_token > old_token);
    let stale = c
        .request(
            "task.progress",
            json!({ "leaseId": old_lease, "fencingToken": old_token, "stage": "progress" }),
        )
        .unwrap_err();
    assert_eq!(stale.code, ErrorCode::Conflict);
}
