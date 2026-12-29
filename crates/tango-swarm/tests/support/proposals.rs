mod common;
use common::TestRoot;
use serde_json::json;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

#[test]
fn proactive_proposals_dedupe_decide_mute_merge_and_commit_validated_actions() {
    let t = TestRoot::new("proposals");
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "proposal-driven work", "autonomy": "autonomous", "budgetCny": 30 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let add_member = |name: &str, caps: serde_json::Value| -> String {
        c.request(
            "member.add",
            json!({ "swarmId": swarm_id, "role": "implementer", "name": name, "capabilities": caps }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string()
    };
    let proposer = add_member("backend", json!(["code"]));
    let helper = add_member("frontend", json!(["code"]));
    let original_task = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "original coding task",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let original_detail = c
        .request("task.get", json!({ "taskId": original_task }))
        .unwrap();
    let original_assignee = original_detail["task"]["assigneeMemberId"]
        .as_str()
        .unwrap()
        .to_string();

    // Invalid proposals are rejected before any state changes.
    let bad_member = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": "m-missing",
                "kind": "share_context",
                "payload": {"contract": "x"},
            }),
        )
        .unwrap_err();
    assert_eq!(bad_member.code, tango_swarm::protocol::ErrorCode::NotFound);
    let bad_kind = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "grant_root",
                "payload": {},
            }),
        )
        .unwrap_err();
    assert_eq!(bad_kind.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    let bad_payload = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "share_context",
                "payload": "not-an-object",
            }),
        )
        .unwrap_err();
    assert_eq!(bad_payload.code, tango_swarm::protocol::ErrorCode::InvalidRequest);

    // Context sharing is deduplicated by content + association and routed through the proposal ledger.
    let shared = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "share_context",
                "taskId": original_task,
                "payload": {"contract": {"path": "/v1/items", "method": "POST"}},
                "idempotencyKey": "share-api-v1",
            }),
        )
        .unwrap();
    let shared_id = shared["proposalId"].as_str().unwrap().to_string();
    assert_eq!(shared["duplicate"], false);
    let duplicate = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "share_context",
                "taskId": original_task,
                "payload": {"contract": {"method": "POST", "path": "/v1/items"}},
            }),
        )
        .unwrap();
    assert_eq!(duplicate["proposalId"], shared_id);
    assert_eq!(duplicate["duplicate"], true);

    // Proposing a task does not mutate the graph until a Coordinator decision commits it.
    let proposed = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": maker(&proposer),
                "kind": "propose_task",
                "payload": {
                    "task": {
                        "title": "add regression test",
                        "risk": "low",
                        "requiredCapabilities": ["code"]
                    }
                },
            }),
        );
    // proposer must be a real member id (the helper call above intentionally fails validation).
    assert!(proposed.is_err());
    let proposed = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "propose_task",
                "payload": {
                    "task": {
                        "title": "add regression test",
                        "risk": "low",
                        "requiredCapabilities": ["code"]
                    }
                },
            }),
        )
        .unwrap();
    let proposed_id = proposed["proposalId"].as_str().unwrap().to_string();
    let before_tasks = c
        .request("task.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(before_tasks["tasks"].as_array().unwrap().len(), 1);
    let accepted = c
        .request(
            "proposal.decide",
            json!({
                "proposalId": proposed_id,
                "decision": "accept",
                "decidedBy": "coordinator",
                "reason": "fits testing gap",
            }),
        )
        .unwrap();
    assert_eq!(accepted["status"], "accepted");
    let created_task = accepted["result"]["taskId"].as_str().unwrap().to_string();
    let task_detail = c
        .request("task.get", json!({ "taskId": created_task }))
        .unwrap();
    assert_eq!(task_detail["task"]["title"], "add regression test");
    let proposed_assignee = task_detail["task"]["assigneeMemberId"]
        .as_str()
        .expect("proposed task dispatched to an idle member");
    assert_ne!(proposed_assignee, original_assignee);
    assert!([proposer.as_str(), helper.as_str()].contains(&proposed_assignee));

    // High-priority risk reports can be escalated to the user channel.
    let risk = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "report_risk",
                "payload": {"summary": "possible data exposure", "source": "web"},
            }),
        )
        .unwrap();
    let risk_id = risk["proposalId"].as_str().unwrap().to_string();
    assert_eq!(risk["priority"], 10);
    let escalated = c
        .request(
            "proposal.decide",
            json!({
                "proposalId": risk_id,
                "decision": "escalate",
                "decidedBy": "coordinator",
                "reason": "needs user decision",
            }),
        )
        .unwrap();
    assert_eq!(escalated["status"], "escalated");

    // Muting suppresses duplicate notifications while keeping evidence in the audit log.
    let noisy = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "report_blocker",
                "taskId": original_task,
                "payload": {"blocker": "same flaky test"},
            }),
        )
        .unwrap();
    let noisy_id = noisy["proposalId"].as_str().unwrap().to_string();
    c.request(
        "proposal.decide",
        json!({
            "proposalId": noisy_id,
            "decision": "mute",
            "decidedBy": "coordinator",
            "reason": "known issue",
        }),
    )
    .unwrap();
    let muted_repeat = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "report_blocker",
                "taskId": original_task,
                "payload": {"blocker": "same flaky test"},
            }),
        )
        .unwrap();
    assert_eq!(muted_repeat["proposalId"], noisy_id);
    assert_eq!(muted_repeat["duplicate"], true);
    assert_eq!(muted_repeat["status"], "muted");

    // Merging links a duplicate into an existing proposal and is visible on both records.
    let first = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "missing_acceptance",
                "payload": {"gap": "error path untested"},
            }),
        )
        .unwrap()["proposalId"]
        .as_str()
        .unwrap()
        .to_string();
    let second = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": helper,
                "kind": "missing_acceptance",
                "payload": {"gap": "timeout path untested"},
            }),
        )
        .unwrap()["proposalId"]
        .as_str()
        .unwrap()
        .to_string();
    let merged = c
        .request(
            "proposal.decide",
            json!({
                "proposalId": second,
                "decision": "merge",
                "mergeIntoProposalId": first,
                "decidedBy": "coordinator",
                "reason": "same acceptance area",
            }),
        )
        .unwrap();
    assert_eq!(merged["status"], "merged");
    assert_eq!(merged["mergedInto"], first);
    let merged_repeat = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": helper,
                "kind": "missing_acceptance",
                "payload": {"gap": "timeout path untested"},
            }),
        )
        .unwrap();
    assert_eq!(merged_repeat["proposalId"], second);
    assert_eq!(merged_repeat["status"], "merged");
    assert_eq!(merged_repeat["mergedInto"], first);
    let list_first = c
        .request("proposal.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let first_doc = list_first["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["proposalId"] == first.as_str())
        .unwrap();
    assert_eq!(first_doc["mergedProposals"], json!([second]));

    // Accepting a takeover request commits through validated task.takeover semantics.
    let taker = add_member("helper", json!(["code"]));
    let detail = c
        .request("task.get", json!({ "taskId": original_task }))
        .unwrap();
    let old_lease = detail["leases"][0]["leaseId"].as_str().unwrap().to_string();
    let old_token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    let takeover_proposal = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "request_takeover",
                "taskId": original_task,
                "payload": {"taskId": original_task, "toMemberId": taker},
            }),
        )
        .unwrap();
    let takeover_id = takeover_proposal["proposalId"].as_str().unwrap().to_string();
    let accepted_takeover = c
        .request(
            "proposal.decide",
            json!({
                "proposalId": takeover_id,
                "decision": "accept",
                "decidedBy": "coordinator",
                "reason": "helper takes over",
            }),
        )
        .unwrap();
    assert_eq!(accepted_takeover["status"], "accepted");
    assert_eq!(accepted_takeover["result"]["assigneeMemberId"], taker);
    let new_lease = accepted_takeover["result"]["leaseId"].as_str().unwrap().to_string();
    assert_ne!(new_lease, old_lease);
    let stale = c
        .request(
            "task.progress",
            json!({
                "leaseId": old_lease,
                "fencingToken": old_token,
                "stage": "progress",
                "message": "stale after accepted takeover",
            }),
        )
        .unwrap_err();
    assert_eq!(stale.code, tango_swarm::protocol::ErrorCode::Conflict);

    // Rejection is terminal and filtered listing exposes each lifecycle state.
    let rejected = c
        .request(
            "proposal.decide",
            json!({
                "proposalId": first,
                "decision": "reject",
                "decidedBy": "coordinator",
                "reason": "covered by another criterion",
            }),
        )
        .unwrap();
    assert_eq!(rejected["status"], "rejected");
    let again = c
        .request(
            "proposal.decide",
            json!({ "proposalId": first, "decision": "accept" }),
        )
        .unwrap_err();
    assert_eq!(again.code, tango_swarm::protocol::ErrorCode::Conflict);
    for (status, expected) in [
        ("accepted", 2),
        ("escalated", 1),
        ("muted", 1),
        ("merged", 1),
        ("rejected", 1),
    ] {
        let filtered = c
            .request(
                "proposal.list",
                json!({ "swarmId": swarm_id, "status": status }),
            )
            .unwrap();
        assert_eq!(
            filtered["proposals"].as_array().unwrap().len(),
            expected,
            "status {status}: {filtered}"
        );
    }
    let by_task = c
        .request(
            "proposal.list",
            json!({ "swarmId": swarm_id, "taskId": original_task }),
        )
        .unwrap();
    assert!(by_task["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["proposalId"] == shared_id.as_str()));
    let missing = c
        .request(
            "proposal.decide",
            json!({ "proposalId": "prop-missing", "decision": "accept" }),
        )
        .unwrap_err();
    assert_eq!(missing.code, tango_swarm::protocol::ErrorCode::NotFound);

    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 1000 }))
        .unwrap();
    let kinds: Vec<String> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    for expected in [
        "proposal.created",
        "proposal.accepted",
        "proposal.escalated",
        "proposal.muted",
        "proposal.merged",
        "proposal.rejected",
        "task.created",
        "task.takeover",
    ] {
        assert!(kinds.contains(&expected.to_string()), "missing {expected}: {kinds:?}");
    }

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

fn maker(existing: &str) -> String {
    format!("{existing}-invalid")
}

#[test]
fn proactive_proposals_route_to_related_task_members_and_respect_budget() {
    let t = TestRoot::new("proposals-routing-budget");
    let root = SwarmRoot::at(&t.path);
    let cfg = SwarmConfig {
        proactive_message_budget: 1,
        ..SwarmConfig::default()
    };
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": "routing", "autonomy": "guarded", "budgetCny": 5}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let target = c
        .request(
            "member.add",
            json!({"swarmId": swarm_id, "role": "implementer", "name": "target", "capabilities": ["code"]}),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let other = c
        .request(
            "member.add",
            json!({"swarmId": swarm_id, "role": "implementer", "name": "other", "capabilities": ["code"]}),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_id = c
        .request(
            "task.create",
            json!({"swarmId": swarm_id, "title": "frontend task", "requiredCapabilities": ["code"]}),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({"taskId": task_id})).unwrap();
    let assignee = detail["task"]["assigneeMemberId"].as_str().unwrap();
    let proposer = if assignee == target { &other } else { &target };
    let created = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "share_context",
                "taskId": task_id,
                "payload": {"contract": "api-v1"},
            }),
        )
        .unwrap();
    let routed = created["routedMembers"].as_array().unwrap();
    assert!(routed.iter().any(|m| m == assignee), "{created}");
    assert!(!routed.iter().any(|m| m == proposer), "{created}");
    let messages = c
        .request("message.list", json!({"swarmId": swarm_id}))
        .unwrap();
    let notification = messages["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["intent"] == "context_ref" && m["recipientMemberId"] == assignee)
        .expect("routed context message");
    assert_eq!(notification["payload"]["contract"], "api-v1");
    // No broadcast copy went to the unrelated member.
    assert!(!messages["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["intent"] == "context_ref"
            && m["recipientMemberId"] == json!(proposer)));
    let exhausted = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "report_blocker",
                "payload": {"note": "second proposal"},
            }),
        )
        .unwrap_err();
    assert_eq!(exhausted.code, tango_swarm::protocol::ErrorCode::Conflict);
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn propose_split_and_request_help_respect_validation_and_budget_constraints() {
    let t = TestRoot::new("proposals-constraints");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": "proposal constraints", "autonomy": "guarded", "budgetCny": 1.0, "maxAttempts": 2}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let proposer = c
        .request(
            "member.add",
            json!({"swarmId": swarm_id, "role": "implementer", "name": "proposer", "capabilities": ["code"]}),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let split = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "propose_split",
                "payload": {
                    "tasks": [
                        {"ref": "a", "title": "part A", "requiredCapabilities": ["code"]},
                        {"ref": "b", "title": "part B", "dependsOn": ["a"], "requiredCapabilities": ["code"]}
                    ]
                },
            }),
        )
        .unwrap();
    let accepted = c
        .request(
            "proposal.decide",
            json!({"proposalId": split["proposalId"], "decision": "accept", "decidedBy": "coordinator"}),
        )
        .unwrap();
    let tasks = accepted["result"]["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2, "{accepted}");
    let task_a = tasks[0]["taskId"].as_str().unwrap();
    let task_b = tasks[1]["taskId"].as_str().unwrap();
    let detail_b = c.request("task.get", json!({"taskId": task_b})).unwrap();
    assert!(detail_b["dependencies"].as_array().unwrap().iter().any(|d| d == task_a));

    // Split tasks cannot bypass the Swarm maxAttempts cap.
    let bad_split = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "propose_split",
                "payload": {"tasks": [{"ref": "x", "title": "too many", "maxAttempts": 9}]},
            }),
        )
        .unwrap();
    let rejected = c
        .request(
            "proposal.decide",
            json!({"proposalId": bad_split["proposalId"], "decision": "accept"}),
        )
        .unwrap_err();
    assert_eq!(rejected.code, tango_swarm::protocol::ErrorCode::InvalidRequest);

    // request_help is validated through create_task and cannot dispatch past a hard budget.
    let extra = c
        .request(
            "member.add",
            json!({"swarmId": swarm_id, "role": "implementer", "name": "supporter", "capabilities": ["code"]}),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let _ = &extra;
    c.request(
        "cost.record",
        json!({"swarmId": swarm_id, "amountCny": 1.0, "kind": "model"}),
    )
    .unwrap();
    let help = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "request_help",
                "payload": {"task": {"title": "help with docs", "requiredCapabilities": ["code"]}},
            }),
        )
        .unwrap();
    let accepted = c
        .request(
            "proposal.decide",
            json!({"proposalId": help["proposalId"], "decision": "accept", "decidedBy": "coordinator"}),
        )
        .unwrap();
    let help_task = accepted["result"]["taskId"].as_str().unwrap();
    let help_detail = c.request("task.get", json!({"taskId": help_task})).unwrap();
    assert_eq!(help_detail["task"]["assigneeMemberId"], serde_json::Value::Null, "{help_detail}");
    assert!(matches!(
        help_detail["task"]["status"].as_str().unwrap(),
        "pending" | "ready"
    ));
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn proactive_reasoning_budget_rejects_over_budget_proposals() {
    let t = TestRoot::new("proposals-reasoning-budget");
    let root = SwarmRoot::at(&t.path);
    let cfg = SwarmConfig {
        proactive_reasoning_budget_cny: 1.5,
        ..SwarmConfig::default()
    };
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request("swarm.create", json!({"goal": "budget", "autonomy": "guarded", "budgetCny": 5}))
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let proposer = c
        .request(
            "member.add",
            json!({"swarmId": swarm_id, "role": "implementer", "name": "p", "capabilities": ["code"]}),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "proposal.create",
        json!({
            "swarmId": swarm_id,
            "proposerMemberId": proposer,
            "kind": "report_blocker",
            "payload": {"note": "one", "estimatedCostCny": 1.0},
        }),
    )
    .unwrap();
    let over = c
        .request(
            "proposal.create",
            json!({
                "swarmId": swarm_id,
                "proposerMemberId": proposer,
                "kind": "report_blocker",
                "payload": {"note": "two", "estimatedCostCny": 1.0},
            }),
        )
        .unwrap_err();
    assert_eq!(over.code, tango_swarm::protocol::ErrorCode::Conflict);
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn risk_reports_bypass_proactive_budget_and_dedupe_repeated_alerts() {
    let t = TestRoot::new("proposals-risk-priority");
    let root = SwarmRoot::at(&t.path);
    let cfg = SwarmConfig {
        proactive_message_budget: 1,
        ..SwarmConfig::default()
    };
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "risk reporting", "autonomy": "autonomous", "budgetCny": 5 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member = c
        .request(
            "member.add",
            json!({"swarmId": swarm_id, "role": "implementer", "name": "worker", "capabilities": ["code"]}),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let normal = c
        .request(
            "proposal.create",
            json!({"swarmId": swarm_id, "proposerMemberId": member, "kind": "report_blocker",
                   "payload": {"blocker": "build is red"}}),
        )
        .unwrap();
    assert_eq!(normal["priority"], 0);
    let over_budget = c
        .request(
            "proposal.create",
            json!({"swarmId": swarm_id, "proposerMemberId": member, "kind": "report_blocker",
                   "payload": {"blocker": "another blocker"}}),
        )
        .unwrap_err();
    assert_eq!(over_budget.code, tango_swarm::protocol::ErrorCode::Conflict);

    let risk = c
        .request(
            "proposal.create",
            json!({"swarmId": swarm_id, "proposerMemberId": member, "kind": "report_risk",
                   "payload": {"summary": "credential leaked in log"}}),
        )
        .unwrap();
    assert_eq!(risk["priority"], 10);
    assert_eq!(risk["highPriority"], true);
    let risk_id = risk["proposalId"].as_str().unwrap().to_string();

    // Repeated identical risk alerts merge into one record instead of flooding notifications.
    let duplicate = c
        .request(
            "proposal.create",
            json!({"swarmId": swarm_id, "proposerMemberId": member, "kind": "report_risk",
                   "payload": {"summary": "credential leaked in log"}}),
        )
        .unwrap();
    assert_eq!(duplicate["duplicate"], true);
    assert_eq!(duplicate["proposalId"], risk_id);
    let list = c
        .request("proposal.list", json!({"swarmId": swarm_id}))
        .unwrap();
    let risks: Vec<_> = list["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["kind"] == "report_risk")
        .collect();
    assert_eq!(risks.len(), 1);
    assert_eq!(risks[0]["highPriority"], true);
    let muted = c
        .request(
            "proposal.decide",
            json!({"proposalId": risk_id, "decision": "mute", "reason": "tracked in incident channel"}),
        )
        .unwrap();
    assert_eq!(muted["status"], "muted");

    c.request("runtime.shutdown", json!({"graceMs": 500})).unwrap();
    srv.wait().unwrap();
}
