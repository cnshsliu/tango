mod common;
use common::TestRoot;
use serde_json::json;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn start(tag: &str) -> (TestRoot, SwarmRoot, RunningServer, Client) {
    let t = TestRoot::new(tag);
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let client = Client::connect_local(&root).unwrap();
    (t, root, srv, client)
}

fn stop(srv: RunningServer, client: Client) {
    let _ = client.request("runtime.shutdown", json!({ "graceMs": 500 }));
    let _ = srv.wait();
}

#[test]
fn dependency_dispatch_lease_fencing_and_attempt_limits() {
    let (_t, _root, srv, c) = start("collab-dispatch");
    let swarm = c
        .request(
            "swarm.create",
            json!({
                "goal": "implement feature",
                "autonomy": "autonomous",
                "budgetCny": 50,
                "maxConcurrency": 1,
                "maxAttempts": 3,
            }),
        )
        .unwrap();
    let swarm_id = swarm["swarmId"].as_str().unwrap().to_string();

    let member = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "worker-a",
                "capabilities": ["code"],
            }),
        )
        .unwrap();
    let member_id = member["memberId"].as_str().unwrap().to_string();

    let t1 = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "first task",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap();
    let t1_id = t1["taskId"].as_str().unwrap().to_string();

    // T2 depends on T1 and cannot be dispatched until T1 completes.
    let t2 = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "second task",
                "risk": "low",
                "dependsOn": [t1_id],
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap();
    let t2_id = t2["taskId"].as_str().unwrap().to_string();

    let task1 = c
        .request("task.get", json!({ "taskId": t1_id }))
        .unwrap();
    assert_eq!(task1["task"]["status"], "assigned");
    assert_eq!(task1["task"]["assigneeMemberId"], member_id);
    assert_eq!(task1["task"]["attempt"], 1);
    let lease1 = task1["leases"][0].clone();
    let lease1_id = lease1["leaseId"].as_str().unwrap().to_string();
    let token1 = lease1["fencingToken"].as_i64().unwrap();

    let task2 = c
        .request("task.get", json!({ "taskId": t2_id }))
        .unwrap();
    assert_eq!(task2["task"]["status"], "pending");

    // Start progress; stale fencing token is rejected.
    c.request(
        "task.progress",
        json!({
            "leaseId": lease1_id,
            "fencingToken": token1,
            "stage": "started",
        }),
    )
    .unwrap();
    let err = c
        .request(
            "lease.renew",
            json!({ "leaseId": lease1_id, "fencingToken": token1 + 99 }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);
    let renewed = c
        .request(
            "lease.renew",
            json!({ "leaseId": lease1_id, "fencingToken": token1, "ttlMs": 5000 }),
        )
        .unwrap();
    assert!(renewed["expiresAtMs"].as_i64().unwrap() > 0);

    // Completion without a deliverable is rejected.
    let err = c
        .request(
            "task.complete",
            json!({ "leaseId": lease1_id, "fencingToken": token1 }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);

    let deliverable = c
        .request(
            "deliverable.add",
            json!({
                "taskId": t1_id,
                "leaseId": lease1_id,
                "fencingToken": token1,
                "kind": "patch",
                "summary": "working patch",
                "evidence": { "tests": "pass" },
            }),
        )
        .unwrap();
    assert!(deliverable["deliverableId"].as_str().unwrap().starts_with("d-"));

    let done = c
        .request(
            "task.complete",
            json!({ "leaseId": lease1_id, "fencingToken": token1 }),
        )
        .unwrap();
    assert_eq!(done["status"], "completed");

    // T2 is dispatched now that its dependency is complete and the member is idle.
    let task2 = c
        .request("task.get", json!({ "taskId": t2_id }))
        .unwrap();
    assert_eq!(task2["task"]["status"], "assigned");
    assert_eq!(task2["task"]["attempt"], 1);
    let lease2 = task2["leases"][0].clone();
    let lease2_id = lease2["leaseId"].as_str().unwrap().to_string();
    let token2 = lease2["fencingToken"].as_i64().unwrap();
    assert!(token2 > token1, "fencing token must be monotonic");

    // Failure retries up to maxAttempts and then pauses while emitting exhaustion.
    let first_failure = c
        .request(
            "task.fail",
            json!({ "leaseId": lease2_id, "fencingToken": token2, "reason": "tests failed" }),
        )
        .unwrap();
    assert_eq!(first_failure["status"], "rework");
    let task2 = c
        .request("task.get", json!({ "taskId": t2_id }))
        .unwrap();
    assert_eq!(task2["task"]["attempt"], 2);
    let lease3_id = task2["task"]["leaseId"].as_str().unwrap().to_string();
    let lease3 = task2["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["leaseId"] == lease3_id)
        .unwrap()
        .clone();
    let token3 = lease3["fencingToken"].as_i64().unwrap();
    assert!(token3 > token2);
    // Old lease / old token stay invalid.
    let err = c
        .request(
            "task.complete",
            json!({ "leaseId": lease2_id, "fencingToken": token2 }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);

    c.request(
        "task.fail",
        json!({ "leaseId": lease3_id, "fencingToken": token3, "reason": "still failing" }),
    )
    .unwrap();
    let task2 = c
        .request("task.get", json!({ "taskId": t2_id }))
        .unwrap();
    assert_eq!(task2["task"]["attempt"], 3);
    let lease4_id = task2["task"]["leaseId"].as_str().unwrap().to_string();
    let lease4 = task2["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["leaseId"] == lease4_id)
        .unwrap()
        .clone();
    let token4 = lease4["fencingToken"].as_i64().unwrap();
    let exhausted = c
        .request(
            "task.fail",
            json!({ "leaseId": lease4_id, "fencingToken": token4, "reason": "third failure" }),
        )
        .unwrap();
    assert_eq!(exhausted["status"], "paused");
    assert_eq!(exhausted["exhausted"], true);

    let mut sub = c.subscribe(Some(0), None).unwrap();
    let mut kinds = Vec::new();
    loop {
        match sub.next(std::time::Duration::from_millis(200)).unwrap() {
            tango_swarm::client::StreamItem::Event(e) => kinds.push(e.kind),
            tango_swarm::client::StreamItem::Timeout => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(kinds.contains(&"task.assigned".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"lease.granted".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"task.attempts_exhausted".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"deliverable.added".to_string()), "{kinds:?}");
    stop(srv, c);
}

#[test]
fn independent_review_and_acceptance_gate_swarm_completion() {
    let (_t, _root, srv, c) = start("collab-review");
    let created = c
        .request(
            "swarm.create",
            json!({
                "goal": "secure change",
                "autonomy": "supervised",
                "budgetCny": 100,
                "acceptance": [
                    { "id": "c1", "text": "reviewed and tested", "required": true },
                    {
                        "id": "c2",
                        "text": "user signs off on the release",
                        "required": true,
                        "requiresUserConfirmation": true
                    }
                ],
            }),
        )
        .unwrap();
    let swarm_id = created["swarmId"].as_str().unwrap().to_string();
    let implementer = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "dev",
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
                "name": "rev",
                "capabilities": ["review"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "high risk migration",
                "risk": "high",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap();
    let task_id = task["taskId"].as_str().unwrap().to_string();
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(detail["task"]["status"], "assigned");
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let lease = detail["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["leaseId"] == lease_id.as_str())
        .unwrap()
        .clone();
    let token = lease["fencingToken"].as_i64().unwrap();
    let first_deliverable = c
        .request(
            "deliverable.add",
            json!({
                "taskId": task_id,
                "leaseId": lease_id,
                "fencingToken": token,
                "kind": "commit",
                "refUri": "git:abc123",
                "summary": "migration commit v1",
            }),
        )
        .unwrap()["deliverableId"]
        .as_str()
        .unwrap()
        .to_string();
    let current_deliverable = c
        .request(
            "deliverable.add",
            json!({
                "taskId": task_id,
                "leaseId": lease_id,
                "fencingToken": token,
                "kind": "commit",
                "refUri": "git:def456",
                "summary": "migration commit v2",
            }),
        )
        .unwrap()["deliverableId"]
        .as_str()
        .unwrap()
        .to_string();
    let done = c
        .request(
            "task.complete",
            json!({ "leaseId": lease_id, "fencingToken": token }),
        )
        .unwrap();
    assert_eq!(done["status"], "review");
    // Self-review is refused.
    let err = c
        .request(
            "task.review",
            json!({
                "taskId": task_id,
                "reviewerMemberId": implementer,
                "approved": true,
                "evidence": { "notes": "self" },
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);
    let reviewed = c
        .request(
            "task.review",
            json!({
                "taskId": task_id,
                "reviewerMemberId": reviewer,
                "approved": true,
                "evidence": { "notes": "independent review ok" },
            }),
        )
        .unwrap();
    assert_eq!(reviewed["status"], "completed");

    let implementer_token = c
        .request(
            "member.session.create",
            json!({ "swarmId": swarm_id, "memberId": implementer, "ttlMs": 60_000 }),
        )
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let reviewer_token = c
        .request(
            "member.session.create",
            json!({ "swarmId": swarm_id, "memberId": reviewer, "ttlMs": 60_000 }),
        )
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // The implementer cannot evaluate the global criterion even via direct RPC or agent.call.
    let err = c
        .request(
            "acceptance.evaluate",
            json!({
                "swarmId": swarm_id,
                "criterionId": "c1",
                "status": "satisfied",
                "evaluatedBy": implementer,
                "evidence": { "deliverableId": current_deliverable, "tests": "pass" },
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);
    let err = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": implementer_token,
                "swarmId": swarm_id,
                "memberId": implementer,
                "action": "acceptance_evaluate",
                "params": {
                    "criterionId": "c1",
                    "status": "satisfied",
                    "evidence": { "deliverableId": current_deliverable, "tests": "pass" },
                },
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);

    // Empty evidence and stale artifact references are rejected for reviewers too.
    let err = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": reviewer_token,
                "swarmId": swarm_id,
                "memberId": reviewer,
                "action": "acceptance_evaluate",
                "params": { "criterionId": "c1", "status": "satisfied", "evidence": {} },
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    let err = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": reviewer_token,
                "swarmId": swarm_id,
                "memberId": reviewer,
                "action": "acceptance_evaluate",
                "params": {
                    "criterionId": "c1",
                    "status": "satisfied",
                    "evidence": { "deliverableId": first_deliverable, "tests": "pass v1" },
                },
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);

    // A user-only confirmation criterion cannot be satisfied by a reviewer/agent.
    let err = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": reviewer_token,
                "swarmId": swarm_id,
                "memberId": reviewer,
                "action": "acceptance_evaluate",
                "params": {
                    "criterionId": "c2",
                    "status": "satisfied",
                    "evidence": { "deliverableId": current_deliverable, "notes": "looks good" },
                },
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);
    let err = c
        .request(
            "acceptance.evaluate",
            json!({
                "swarmId": swarm_id,
                "criterionId": "c2",
                "status": "satisfied",
                "evaluatedBy": reviewer,
                "evidence": { "deliverableId": current_deliverable, "notes": "looks good" },
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);

    // Trusted direct user RPC confirms the user-only criterion.
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": swarm_id,
            "criterionId": "c2",
            "status": "satisfied",
            "evaluatedBy": "user",
            "evidence": { "deliverableId": current_deliverable, "confirmedByUser": true },
        }),
    )
    .unwrap();

    // A reviewer cannot call acceptance satisfied while structured checks say failed/unverified.
    let unverified = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": reviewer_token,
                "swarmId": swarm_id,
                "memberId": reviewer,
                "action": "acceptance_evaluate",
                "params": {
                    "criterionId": "c1",
                    "status": "satisfied",
                    "evidence": {
                        "deliverableId": current_deliverable,
                        "verificationChecks": [
                            {"name": "unit", "passed": true},
                            {"name": "browser", "passed": false, "status": "unverified"}
                        ]
                    },
                },
            }),
        )
        .unwrap_err();
    assert_eq!(unverified.code, tango_swarm::protocol::ErrorCode::Conflict, "{unverified:?}");
    assert!(unverified.message.contains("failed or unverified"), "{unverified:?}");

    // Independent reviewer authority with current-artifact evidence satisfies the global criterion.
    let satisfied = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": reviewer_token,
                "swarmId": swarm_id,
                "memberId": reviewer,
                "action": "acceptance_evaluate",
                "params": {
                    "criterionId": "c1",
                    "status": "satisfied",
                    "evidence": { "deliverableId": current_deliverable, "tests": "pass v2" },
                },
            }),
        )
        .unwrap();
    assert_eq!(satisfied["result"]["status"], "satisfied");

    let status = c
        .request("swarm.get", json!({ "swarmId": swarm_id }))
        .unwrap();
    let states = status["acceptanceStates"].as_array().unwrap();
    let c1 = states.iter().find(|s| s["criterionId"] == "c1").unwrap();
    assert_eq!(c1["status"], "satisfied");
    assert_eq!(c1["updatedBy"], reviewer);
    assert_eq!(c1["evidence"]["deliverableId"], current_deliverable);
    let c2 = states.iter().find(|s| s["criterionId"] == "c2").unwrap();
    assert_eq!(c2["status"], "satisfied");
    assert_eq!(c2["updatedBy"], "user");
    assert_eq!(status["swarm"]["state"], "completed");
    stop(srv, c);
}

#[test]
fn pause_revokes_leases_resume_dispatches_new_fencing_token() {
    let (_t, _root, srv, c) = start("collab-pause");
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "pause test", "autonomy": "autonomous", "budgetCny": 10 }),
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
                "name": "w",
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
                "title": "paused work",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    let paused = c
        .request("swarm.pause", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["revokedLeases"], 1);
    // Paused swarm rejects lease renewal and new dispatch.
    let err = c
        .request(
            "lease.renew",
            json!({ "leaseId": lease_id, "fencingToken": token }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);
    let resumed = c
        .request("swarm.resume", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(resumed["state"], "running");
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(detail["task"]["status"], "assigned");
    let new_lease = detail["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["status"] == "active")
        .unwrap()
        .clone();
    assert_ne!(new_lease["leaseId"], lease_id.as_str());
    assert!(new_lease["fencingToken"].as_i64().unwrap() > token);
    assert_eq!(detail["task"]["assigneeMemberId"], member_id);
    stop(srv, c);
}

#[test]
fn messages_actions_and_versioned_handoff_are_durable_and_idempotent() {
    let (_t, _root, srv, c) = start("collab-misc");
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "misc test", "autonomy": "guarded", "budgetCny": 5 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let m1 = c
        .request(
            "member.add",
            json!({ "swarmId": swarm_id, "role": "implementer", "name": "a", "capabilities": ["code"] }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let m2 = c
        .request(
            "member.add",
            json!({ "swarmId": swarm_id, "role": "reviewer", "name": "b", "capabilities": ["review"] }),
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
                "title": "work for handoff",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();

    let msg1 = c
        .request(
            "message.send",
            json!({
                "swarmId": swarm_id,
                "senderMemberId": m1,
                "recipientMemberId": m2,
                "taskId": task_id,
                "intent": "request",
                "payload": { "question": "contract?" },
                "idempotencyKey": "msg-key-1",
            }),
        )
        .unwrap();
    let msg2 = c
        .request(
            "message.send",
            json!({
                "swarmId": swarm_id,
                "senderMemberId": m1,
                "recipientMemberId": m2,
                "taskId": task_id,
                "intent": "request",
                "payload": { "question": "contract?" },
                "idempotencyKey": "msg-key-1",
            }),
        )
        .unwrap();
    assert_eq!(msg1["messageId"], msg2["messageId"]);
    assert_eq!(msg2["duplicate"], true);
    let listed = c
        .request("message.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(listed["messages"].as_array().unwrap().len(), 1);

    // Action Ledger high-risk intent requires approval and preserves idempotency.
    let action = c
        .request(
            "action.begin",
            json!({
                "swarmId": swarm_id,
                "taskId": task_id,
                "actor": m1,
                "actionKind": "email.send",
                "risk": "high_risk",
                "idempotencyKey": "send-1",
                "targetService": "smtp.example",
                "paramsDigest": "sha256:deadbeef",
            }),
        )
        .unwrap();
    let action_id = action["actionId"].as_str().unwrap().to_string();
    assert_eq!(action["requiresApproval"], true);
    let duplicate = c
        .request(
            "action.begin",
            json!({
                "swarmId": swarm_id,
                "actor": m1,
                "actionKind": "email.send",
                "risk": "high_risk",
                "idempotencyKey": "send-1",
            }),
        )
        .unwrap();
    assert_eq!(duplicate["actionId"], action_id);
    assert_eq!(duplicate["duplicate"], true);
    let updated = c
        .request(
            "action.update",
            json!({
                "actionId": action_id,
                "state": "unknown",
                "externalEvidence": { "note": "timeout after send" },
            }),
        )
        .unwrap();
    assert_eq!(updated["state"], "unknown");
    let actions = c
        .request("action.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(actions["actions"][0]["risk"], "high_risk");
    assert_eq!(actions["actions"][0]["state"], "unknown");

    // Versioned handoffs require designated recipient acknowledgement.
    let h1 = c
        .request(
            "handoff.create",
            json!({
                "taskId": task_id,
                "fromMemberId": m1,
                "toMemberId": m2,
                "package": { "goal": "finish", "deliverables": [] },
            }),
        )
        .unwrap();
    assert_eq!(h1["version"], 1);
    let handoff_id = h1["handoffId"].as_str().unwrap().to_string();
    let wrong = c
        .request(
            "handoff.acknowledge",
            json!({ "handoffId": handoff_id, "memberId": m1 }),
        )
        .unwrap_err();
    assert_eq!(wrong.code, tango_swarm::protocol::ErrorCode::Conflict);
    let ack = c
        .request(
            "handoff.acknowledge",
            json!({ "handoffId": handoff_id, "memberId": m2 }),
        )
        .unwrap();
    assert_eq!(ack["acknowledged"], true);
    let h2 = c
        .request(
            "handoff.create",
            json!({
                "taskId": task_id,
                "fromMemberId": m1,
                "toMemberId": m2,
                "package": { "goal": "finish v2" },
            }),
        )
        .unwrap();
    assert_eq!(h2["version"], 2);
    let handoffs = c
        .request("handoff.list", json!({ "taskId": task_id }))
        .unwrap();
    assert_eq!(handoffs["handoffs"].as_array().unwrap().len(), 2);
    assert_eq!(handoffs["handoffs"][0]["package"]["goal"], "finish");
    stop(srv, c);
}

#[test]
fn high_risk_tasks_require_l2_l4_layers_and_independent_reviewer_role() {
    let (_t, _root, srv, c) = start("collab-quality-layers");
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "payment migration",
                "autonomy": "guarded",
                "budgetCny": 50,
                "acceptance": [{"id": "c1", "text": "migration verified", "required": true}],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let implementer = c
        .request(
            "member.add",
            json!({"swarmId": swarm_id, "role": "implementer", "name": "impl", "capabilities": ["code"]}),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let other_impl = c
        .request(
            "member.add",
            json!({"swarmId": swarm_id, "role": "implementer", "name": "impl2", "capabilities": ["code", "review"]}),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let reviewer = c
        .request(
            "member.add",
            json!({"swarmId": swarm_id, "role": "reviewer", "name": "rev", "capabilities": ["review"]}),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_id = c
        .request(
            "task.create",
            json!({"swarmId": swarm_id, "title": "migrate payments", "risk": "high", "requiredCapabilities": ["code"]}),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({"taskId": task_id})).unwrap();
    let assignee = detail["task"]["assigneeMemberId"].as_str().unwrap().to_string();
    let (lease_id, token) = {
        let leases = detail["leases"].as_array().unwrap();
        let lease = leases.iter().find(|l| l["status"] == "active").unwrap();
        (
            lease["leaseId"].as_str().unwrap().to_string(),
            lease["fencingToken"].as_i64().unwrap(),
        )
    };
    let _ = &implementer;
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_id,
            "leaseId": lease_id,
            "fencingToken": token,
            "kind": "commit",
            "refUri": "git:abc1234",
            "summary": "migration patch",
            "evidence": {"tests": "cargo test passed"},
        }),
    )
    .unwrap();
    let done = c
        .request(
            "task.complete",
            json!({"leaseId": lease_id, "fencingToken": token}),
        )
        .unwrap();
    assert_eq!(done["status"], "review");
    let wrong_role = if assignee == other_impl { &implementer } else { &other_impl };
    // Even another implementer with review capability cannot satisfy high-risk L2.
    let rejected = c
        .request(
            "task.review",
            json!({
                "taskId": task_id,
                "reviewerMemberId": wrong_role,
                "approved": true,
                "evidence": {"notes": "self-like review"},
            }),
        )
        .unwrap_err();
    assert_eq!(rejected.code, tango_swarm::protocol::ErrorCode::Conflict);
    let reviewed = c
        .request(
            "task.review",
            json!({
                "taskId": task_id,
                "reviewerMemberId": reviewer,
                "approved": true,
                "evidence": {"tests": "independent verification passed"},
            }),
        )
        .unwrap();
    assert_eq!(reviewed["status"], "completed");
    let audit = c
        .request("audit.query", json!({"swarmId": swarm_id, "limit": 500}))
        .unwrap();
    let gate = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "task.quality_gates")
        .expect("quality gates event");
    assert_eq!(
        gate["payload"]["requiredLayers"],
        json!(["L1", "L2", "L3", "L4"])
    );
    assert_eq!(gate["payload"]["l1Evidence"], true);
    stop(srv, c);
}

#[test]
fn l1_verification_evidence_is_required_for_task_completion() {
    let (_t, _root, srv, c) = start("collab-l1-evidence");
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": "low risk copy", "autonomy": "guarded", "budgetCny": 10}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "member.add",
        json!({"swarmId": swarm_id, "role": "implementer", "name": "impl", "capabilities": ["code"]}),
    )
    .unwrap();
    let task_id = c
        .request(
            "task.create",
            json!({"swarmId": swarm_id, "title": "edit copy", "risk": "low", "requiredCapabilities": ["code"]}),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({"taskId": task_id})).unwrap();
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_id,
            "leaseId": lease_id,
            "fencingToken": token,
            "kind": "patch",
            "summary": "changed a word",
        }),
    )
    .unwrap();
    let err = c
        .request(
            "task.complete",
            json!({"leaseId": lease_id, "fencingToken": token}),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);
    assert!(err.message.contains("L1 verification evidence"), "{err}");
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_id,
            "leaseId": lease_id,
            "fencingToken": token,
            "kind": "test",
            "summary": "cargo test passed",
            "evidence": {"testsPassed": 12},
        }),
    )
    .unwrap();
    let completed = c
        .request(
            "task.complete",
            json!({"leaseId": lease_id, "fencingToken": token}),
        )
        .unwrap();
    assert_eq!(completed["status"], "completed");
    stop(srv, c);
}

#[test]
fn repeated_deliverable_add_and_task_complete_are_idempotent() {
    let (_t, _root, srv, c) = start("collab-idempotency");
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": "idempotent delivery", "autonomy": "autonomous", "budgetCny": 10, "maxConcurrency": 1}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "member.add",
        json!({"swarmId": swarm_id, "role": "implementer", "name": "worker", "capabilities": ["code"]}),
    )
    .unwrap();
    let task_id = c
        .request(
            "task.create",
            json!({"swarmId": swarm_id, "title": "deliver once", "risk": "low", "requiredCapabilities": ["code"]}),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({"taskId": task_id})).unwrap();
    let lease_id = detail["leases"][0]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    let deliver = |body: serde_json::Value| {
        let mut params = json!({
            "taskId": task_id,
            "leaseId": lease_id,
            "fencingToken": token,
            "kind": "test",
            "summary": "cargo test passed",
            "evidence": {"testsPassed": 3},
        });
        for (key, value) in body.as_object().unwrap() {
            params[key] = value.clone();
        }
        params
    };
    let first = c
        .request("deliverable.add", deliver(json!({"idempotencyKey": "deliver-once"})))
        .unwrap();
    let first_id = first["deliverableId"].as_str().unwrap().to_string();
    let with_key = c
        .request("deliverable.add", deliver(json!({"idempotencyKey": "deliver-once"})))
        .unwrap();
    assert_eq!(with_key["deliverableId"], first_id);
    assert_eq!(with_key["duplicate"], true);
    let by_content = c.request("deliverable.add", deliver(json!({}))).unwrap();
    assert_eq!(by_content["deliverableId"], first_id);
    assert_eq!(by_content["duplicate"], true);
    let changed = json!({
        "idempotencyKey": "deliver-once",
        "summary": "a different result under the same key",
    });
    let err = c.request("deliverable.add", deliver(changed)).unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);

    let done = c
        .request("task.complete", json!({"leaseId": lease_id, "fencingToken": token}))
        .unwrap();
    assert_eq!(done["status"], "completed");
    let done_again = c
        .request("task.complete", json!({"leaseId": lease_id, "fencingToken": token}))
        .unwrap();
    assert_eq!(done_again["duplicate"], true);
    assert_eq!(done_again["taskId"], task_id);
    let audit = c
        .request("audit.query", json!({"swarmId": swarm_id, "limit": 500}))
        .unwrap();
    let events = audit["events"].as_array().unwrap();
    assert_eq!(events.iter().filter(|e| e["kind"] == "deliverable.added").count(), 1);
    assert_eq!(events.iter().filter(|e| e["kind"] == "task.completed").count(), 1);
    stop(srv, c);
}
