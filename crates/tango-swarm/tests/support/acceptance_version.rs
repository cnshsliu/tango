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

#[test]
fn acceptance_requires_current_artifact_and_user_only_confirmation() {
    let t = TestRoot::new("acceptance-authority");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "acceptance authority",
                "autonomy": "guarded",
                "budgetCny": 20,
                "acceptance": [
                    { "id": "c1", "text": "artifact tests pass", "required": true },
                    {
                        "id": "u1",
                        "text": "user approves scope",
                        "required": true,
                        "evidenceSource": "user_confirmation"
                    }
                ],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let swarm = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(swarm["swarm"]["acceptance"][1]["requiresUserConfirmation"], true);
    let implementer = c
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
    let reviewer = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "reviewer",
                "name": "reviewer",
                "capabilities": ["review"],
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
                "title": "build artifact",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(detail["task"]["assigneeMemberId"], implementer);
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    let first_id = c
        .request(
            "deliverable.add",
            json!({
                "taskId": task_id,
                "leaseId": lease_id,
                "fencingToken": token,
                "kind": "patch",
                "refUri": "git:111111",
                "summary": "v1",
            }),
        )
        .unwrap()["deliverableId"]
        .as_str()
        .unwrap()
        .to_string();
    let current_id = c
        .request(
            "deliverable.add",
            json!({
                "taskId": task_id,
                "leaseId": lease_id,
                "fencingToken": token,
                "kind": "patch",
                "refUri": "git:222222",
                "summary": "v2",
            }),
        )
        .unwrap()["deliverableId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "task.complete",
        json!({ "leaseId": lease_id, "fencingToken": token }),
    )
    .unwrap();

    // Even a trusted user RPC cannot cite an older deliverable as current evidence.
    let stale = c
        .request(
            "acceptance.evaluate",
            json!({
                "swarmId": swarm_id,
                "criterionId": "c1",
                "status": "satisfied",
                "evaluatedBy": "user",
                "evidence": { "deliverableId": first_id, "tests": "pass v1" },
            }),
        )
        .unwrap_err();
    assert_eq!(stale.code, tango_swarm::protocol::ErrorCode::Conflict);
    let unknown = c
        .request(
            "acceptance.evaluate",
            json!({
                "swarmId": swarm_id,
                "criterionId": "c1",
                "status": "satisfied",
                "evaluatedBy": "user",
                "evidence": { "deliverableId": "d-missing" },
            }),
        )
        .unwrap_err();
    assert_eq!(unknown.code, tango_swarm::protocol::ErrorCode::Conflict);
    let stale_ref_uri = c
        .request(
            "acceptance.evaluate",
            json!({
                "swarmId": swarm_id,
                "criterionId": "c1",
                "status": "satisfied",
                "evaluatedBy": reviewer,
                "evidence": { "refUri": "git:111111" },
            }),
        )
        .unwrap_err();
    assert_eq!(stale_ref_uri.code, tango_swarm::protocol::ErrorCode::Conflict);

    // A member/reviewer evaluation must bind non-empty evidence to the current artifact.
    let unbound = c
        .request(
            "acceptance.evaluate",
            json!({
                "swarmId": swarm_id,
                "criterionId": "c1",
                "status": "satisfied",
                "evaluatedBy": reviewer,
                "evidence": { "notes": "looks good" },
            }),
        )
        .unwrap_err();
    assert_eq!(unbound.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    let empty = c
        .request(
            "acceptance.evaluate",
            json!({
                "swarmId": swarm_id,
                "criterionId": "c1",
                "status": "satisfied",
                "evaluatedBy": reviewer,
            }),
        )
        .unwrap_err();
    assert_eq!(empty.code, tango_swarm::protocol::ErrorCode::InvalidRequest);

    // User-only confirmation cannot be supplied by a reviewer.
    let not_user = c
        .request(
            "acceptance.evaluate",
            json!({
                "swarmId": swarm_id,
                "criterionId": "u1",
                "status": "satisfied",
                "evaluatedBy": reviewer,
                "evidence": { "deliverableId": current_id, "confirmedByUser": true },
            }),
        )
        .unwrap_err();
    assert_eq!(not_user.code, tango_swarm::protocol::ErrorCode::Conflict);

    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": swarm_id,
            "criterionId": "c1",
            "status": "satisfied",
            "evaluatedBy": reviewer,
            "evidence": { "deliverableId": current_id, "refUri": "git:222222" },
        }),
    )
    .unwrap();
    let still_running = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(still_running["swarm"]["state"], "running");
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": swarm_id,
            "criterionId": "u1",
            "status": "satisfied",
            "evaluatedBy": "user",
            "evidence": { "deliverableId": current_id, "confirmedByUser": true },
        }),
    )
    .unwrap();
    let completed = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(completed["swarm"]["state"], "completed");
    assert_eq!(completed["acceptanceStates"][0]["updatedBy"], reviewer);
    assert_eq!(completed["acceptanceStates"][1]["updatedBy"], "user");
}
