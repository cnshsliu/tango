mod common;
use common::TestRoot;
use serde_json::{json, Value};
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn criterion_state(c: &Client, swarm_id: &str, criterion: &str) -> Value {
    c.request("swarm.get", json!({ "swarmId": swarm_id }))
        .unwrap()["acceptanceStates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["criterionId"] == criterion)
        .unwrap()
        .clone()
}

#[test]
fn task_linked_acceptance_evidence_is_invalidated_by_new_versions_and_rework() {
    let t = TestRoot::new("acceptance-version");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "versioned acceptance", "autonomy": "guarded", "budgetCny": 20 }),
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
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "artifact task",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leased"]
        .as_i64()
        .or_else(|| detail["leases"][0]["fencingToken"].as_i64())
        .unwrap();

    // Attach an acceptance criterion to the task through versioned goal update.
    c.request(
        "swarm.setGoal",
        json!({
            "swarmId": swarm_id,
            "goal": "versioned acceptance v2",
            "reason": "link criterion to artifact",
            "acceptance": [{
                "id": "acc",
                "text": "artifact tests pass on the current version",
                "required": true,
                "taskId": task_id,
            }],
        }),
    )
    .unwrap();
    let fresh = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(fresh["task"]["status"], "assigned");

    let first = c
        .request(
            "deliverable.add",
            json!({
                "taskId": task_id,
                "leaseId": lease_id,
                "fencingToken": token,
                "kind": "patch",
                "summary": "version 1 patch",
                "evidence": {"tests": "pass v1"},
            }),
        )
        .unwrap();
    let first_id = first["deliverableId"].as_str().unwrap().to_string();
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": swarm_id,
            "criterionId": "acc",
            "status": "satisfied",
            "evaluatedBy": "user",
            "evidence": {"deliverableId": first_id, "tests": "pass v1"},
        }),
    )
    .unwrap();
    assert_eq!(criterion_state(&c, &swarm_id, "acc")["status"], "satisfied");

    // A new deliverable version invalidates the old satisfaction before it can certify v2.
    let second = c
        .request(
            "deliverable.add",
            json!({
                "taskId": task_id,
                "leaseId": lease_id,
                "fencingToken": token,
                "kind": "patch",
                "summary": "version 2 patch",
                "evidence": {"tests": "pass v2"},
            }),
        )
        .unwrap();
    let second_id = second["deliverableId"].as_str().unwrap().to_string();
    let after_deliverable = criterion_state(&c, &swarm_id, "acc");
    assert_eq!(after_deliverable["status"], "pending");
    assert_eq!(after_deliverable["evidence"], json!({}));
    let invalidated = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "kind": "acceptance.invalidated", "limit": 50 }),
        )
        .unwrap();
    let events = invalidated["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["payload"]["reason"], "new_deliverable");
    assert_eq!(events[0]["payload"]["previousStatus"], "satisfied");
    assert_eq!(events[0]["payload"]["previousEvidence"]["deliverableId"], first_id);
    let swarm = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(swarm["swarm"]["state"], "running");

    // Re-evaluate against the new deliverable, then a failure must invalidate it too.
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": swarm_id,
            "criterionId": "acc",
            "status": "satisfied",
            "evaluatedBy": "user",
            "evidence": {"deliverableId": second_id, "tests": "pass v2"},
        }),
    )
    .unwrap();
    assert_eq!(criterion_state(&c, &swarm_id, "acc")["status"], "satisfied");
    c.request(
        "task.fail",
        json!({
            "leaseId": lease_id,
            "fencingToken": token,
            "reason": "integration regression on v2",
        }),
    )
    .unwrap();
    let after_fail = criterion_state(&c, &swarm_id, "acc");
    assert_eq!(after_fail["status"], "pending");
    let invalidated = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "kind": "acceptance.invalidated", "limit": 50 }),
        )
        .unwrap();
    let events = invalidated["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["payload"]["reason"], "task_failed");
    assert_eq!(events[1]["payload"]["previousEvidence"]["deliverableId"], second_id);
}
