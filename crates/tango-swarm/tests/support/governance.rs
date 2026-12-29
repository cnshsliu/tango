mod common;
use common::TestRoot;
use serde_json::json;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn start(tag: &str) -> (TestRoot, RunningServer, Client) {
    let t = TestRoot::new(tag);
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let client = Client::connect_local(&root).unwrap();
    (t, srv, client)
}

#[test]
fn approvals_gate_high_risk_actions_and_leave_audit_trail() {
    let (_t, srv, c) = start("gov-approval");
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "protected work", "autonomy": "autonomous", "budgetCny": 10 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let action = c
        .request(
            "action.begin",
            json!({
                "swarmId": swarm_id,
                "actor": "worker-a",
                "actionKind": "payment.delete",
                "risk": "high_risk",
                "idempotencyKey": "pay-1",
                "targetService": "billing",
            }),
        )
        .unwrap();
    let action_id = action["actionId"].as_str().unwrap().to_string();
    let approval_id = action["approvalId"].as_str().unwrap().to_string();
    assert_eq!(action["requiresApproval"], true);

    // Even `autonomous` cannot execute while the approval is pending.
    let err = c
        .request(
            "action.update",
            json!({ "actionId": action_id, "state": "dispatched" }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);

    let pending = c
        .request("approval.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(pending["approvals"][0]["status"], "pending");
    assert_eq!(pending["approvals"][0]["kind"], "action:high_risk");

    let decided = c
        .request(
            "approval.decide",
            json!({
                "approvalId": approval_id,
                "approved": true,
                "decidedBy": "local-user",
                "reason": "one-time payment deletion",
            }),
        )
        .unwrap();
    assert_eq!(decided["status"], "approved");
    let dispatched = c
        .request(
            "action.update",
            json!({ "actionId": action_id, "state": "dispatched" }),
        )
        .unwrap();
    assert_eq!(dispatched["state"], "dispatched");

    // Denied action can never transition to an executed state.
    let denied_action = c
        .request(
            "action.begin",
            json!({
                "swarmId": swarm_id,
                "actor": "worker-a",
                "actionKind": "email.send",
                "risk": "irreversible",
                "idempotencyKey": "mail-1",
            }),
        )
        .unwrap();
    let denied_id = denied_action["actionId"].as_str().unwrap().to_string();
    let denied_approval = denied_action["approvalId"].as_str().unwrap().to_string();
    c.request(
        "approval.decide",
        json!({
            "approvalId": denied_approval,
            "approved": false,
            "decidedBy": "local-user",
            "reason": "external email forbidden",
        }),
    )
    .unwrap();
    let actions = c
        .request("action.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let denied_row = actions["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["actionId"] == denied_id.as_str())
        .unwrap();
    assert_eq!(denied_row["state"], "denied");
    let err = c
        .request(
            "action.update",
            json!({ "actionId": denied_id, "state": "failed" }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);

    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id }))
        .unwrap();
    let kinds: Vec<String> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    for expected in [
        "swarm.created",
        "action.intended",
        "approval.decided",
        "action.updated",
    ] {
        assert!(kinds.contains(&expected.to_string()), "{kinds:?}");
    }
    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn hard_budget_limits_are_enforced_and_adjustable_only_upward_past_spend() {
    let (_t, srv, c) = start("gov-budget");
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "budgeted work", "autonomy": "autonomous", "budgetCny": 5 }),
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
                "budgetCny": 3,
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let first = c
        .request(
            "cost.record",
            json!({
                "swarmId": swarm_id,
                "memberId": member_id,
                "amountCny": 2.5,
                "kind": "model",
            }),
        )
        .unwrap();
    assert_eq!(first["spentCny"], 2.5);
    assert_eq!(first["remainingCny"], 2.5);
    // Member budget (3) blocks crossing even though swarm still has room.
    let err = c
        .request(
            "cost.record",
            json!({
                "swarmId": swarm_id,
                "memberId": member_id,
                "amountCny": 3.0,
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);
    // Raising the swarm budget below spent is refused.
    let err = c
        .request(
            "swarm.setBudget",
            json!({ "swarmId": swarm_id, "budgetCny": 1 }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);
    let raised = c
        .request(
            "swarm.setBudget",
            json!({ "swarmId": swarm_id, "budgetCny": 20, "reason": "approved increase" }),
        )
        .unwrap();
    assert_eq!(raised["budgetCny"].as_f64(), Some(20.0));
    let second = c
        .request(
            "cost.record",
            json!({
                "swarmId": swarm_id,
                "memberId": member_id,
                "amountCny": 0.4,
                "kind": "model",
            }),
        )
        .unwrap();
    assert_eq!(second["spentCny"], 2.9);
    let status = c
        .request("budget.status", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(status["spentCny"], 2.9);
    assert_eq!(status["members"][0]["spentCny"], 2.9);
    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn local_risk_policy_forbids_kinds_and_adds_approval_requirements() {
    let t = TestRoot::new("gov-policy");
    let root = SwarmRoot::at(&t.path);
    let mut cfg = SwarmConfig::default();
    cfg.risk_policy.forbidden_kinds = vec!["email.".into()];
    cfg.risk_policy.require_approval_kinds = vec!["export.report".into()];
    let _srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "policy-governed work", "autonomy": "autonomous", "budgetCny": 5 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();

    // A forbidden kind is denied by the local policy even in autonomous mode and cannot be lifted.
    let denied = c
        .request(
            "action.begin",
            json!({
                "swarmId": swarm_id,
                "actor": "worker-a",
                "actionKind": "email.send",
                "risk": "read_only",
            }),
        )
        .unwrap();
    assert_eq!(denied["denied"], true);
    assert_eq!(denied["state"], "denied");
    assert_eq!(denied["requiresApproval"], false);
    assert_eq!(denied["policyRule"], "email.");
    let denied_id = denied["actionId"].as_str().unwrap().to_string();
    let err = c
        .request(
            "action.update",
            json!({ "actionId": denied_id, "state": "dispatched" }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);

    // requireApprovalKinds elevates an otherwise read-only action to approval-gated.
    let gated = c
        .request(
            "action.begin",
            json!({
                "swarmId": swarm_id,
                "actor": "worker-a",
                "actionKind": "export.report",
                "risk": "read_only",
            }),
        )
        .unwrap();
    assert_eq!(gated["denied"], false);
    assert_eq!(gated["requiresApproval"], true);
    assert_eq!(gated["policyRule"], "export.report");
    assert!(gated["approvalId"].is_string());
    let err = c
        .request(
            "action.update",
            json!({ "actionId": gated["actionId"], "state": "dispatched" }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);

    // A normal read-only action remains unaffected.
    let allowed = c
        .request(
            "action.begin",
            json!({
                "swarmId": swarm_id,
                "actor": "worker-a",
                "actionKind": "repo.read",
                "risk": "read_only",
            }),
        )
        .unwrap();
    assert_eq!(allowed["denied"], false);
    assert_eq!(allowed["requiresApproval"], false);

    let actions = c
        .request("action.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let row = actions["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["actionId"] == denied_id.as_str())
        .unwrap();
    assert_eq!(row["state"], "denied");
    assert!(row["authorization"].as_str().unwrap().contains("forbidden:email."));
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert!(audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "action.denied" && e["payload"]["rule"] == "email."));
}

#[test]
fn dispatched_action_becomes_unknown_after_restart_and_compensation_links() {
    use tango_swarm::client::Client;
    use tango_swarm::lifecycle::{RunningServer, ServerOptions};
    use tango_swarm::paths::SwarmRoot;
    use tango_swarm::config::SwarmConfig;
    use common::TestRoot;

    let t = TestRoot::new("governance-unknown-compensation");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(
        root.clone(),
        SwarmConfig::default(),
    ))
    .unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": "ledger recovery", "autonomy": "autonomous", "budgetCny": 10}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let begun = c
        .request(
            "action.begin",
            json!({
                "swarmId": swarm_id,
                "actor": "worker-a",
                "actionKind": "draft.publish",
                "risk": "compensable",
                "idempotencyKey": "publish-1",
            }),
        )
        .unwrap();
    let action_id = begun["actionId"].as_str().unwrap().to_string();
    c.request(
        "action.update",
        json!({"actionId": action_id, "state": "dispatched"}),
    )
    .unwrap();
    // Invalid transition is rejected (cannot go dispatched -> intended/dispatched?).
    let invalid = c
        .request(
            "action.update",
            json!({"actionId": action_id, "state": "failed"}),
        )
        .unwrap();
    assert_eq!(invalid["state"], "failed");
    let replay = c
        .request(
            "action.update",
            json!({"actionId": action_id, "state": "unknown"}),
        )
        .unwrap_err();
    assert_eq!(replay.code, tango_swarm::protocol::ErrorCode::Conflict);
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();

    let srv = RunningServer::start(ServerOptions::new(
        root.clone(),
        SwarmConfig::default(),
    ))
    .unwrap();
    let c = Client::connect_local(&root).unwrap();
    let actions = c.request("action.list", json!({"swarmId": swarm_id})).unwrap();
    assert_eq!(actions["actions"][0]["state"], "failed");
    // New in-flight action survives simulated crash as unknown.
    let in_flight = c
        .request(
            "action.begin",
            json!({
                "swarmId": swarm_id,
                "actor": "worker-a",
                "actionKind": "draft.publish",
                "risk": "compensable",
                "idempotencyKey": "publish-2",
            }),
        )
        .unwrap()["actionId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "action.update",
        json!({"actionId": in_flight, "state": "dispatched"}),
    )
    .unwrap();
    let compensation = c
        .request(
            "action.begin",
            json!({
                "swarmId": swarm_id,
                "actor": "worker-a",
                "actionKind": "draft.unpublish",
                "risk": "compensable",
                "idempotencyKey": "unpublish-1",
                "compensationFor": in_flight,
            }),
        )
        .unwrap();
    assert_eq!(compensation["compensationFor"], in_flight);
    let missing = c
        .request(
            "action.begin",
            json!({
                "swarmId": swarm_id,
                "actor": "worker-a",
                "actionKind": "draft.unpublish",
                "risk": "compensable",
                "compensationFor": "a-missing",
            }),
        )
        .unwrap_err();
    assert_eq!(missing.code, tango_swarm::protocol::ErrorCode::NotFound);
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();

    let srv = RunningServer::start(ServerOptions::new(
        root.clone(),
        SwarmConfig::default(),
    ))
    .unwrap();
    let c = Client::connect_local(&root).unwrap();
    let actions = c.request("action.list", json!({"swarmId": swarm_id})).unwrap();
    let row = actions["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["actionId"] == in_flight.as_str())
        .unwrap();
    assert_eq!(row["state"], "unknown", "{row}");
    let events = c.request("audit.query", json!({"swarmId": swarm_id, "limit": 500})).unwrap();
    assert!(events["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["kind"] == "action.reconciled_unknown"));
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn exhausted_team_budget_blocks_dispatch_and_topup_resumes_scheduling() {
    let t = common::TestRoot::new("governance-budget-topup");
    let root = tango_swarm::paths::SwarmRoot::at(&t.path);
    let srv = tango_swarm::lifecycle::RunningServer::start(
        tango_swarm::lifecycle::ServerOptions::new(
            root.clone(),
            tango_swarm::config::SwarmConfig::default(),
        ),
    )
    .unwrap();
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": "budget topup", "autonomy": "guarded", "budgetCny": 1.0}),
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
    c.request(
        "cost.record",
        json!({"swarmId": swarm_id, "amountCny": 1.0, "kind": "model"}),
    )
    .unwrap();
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "queued until topup",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let blocked = c.request("task.get", json!({"taskId": task_id})).unwrap();
    assert_eq!(blocked["task"]["status"], "pending", "{blocked}");
    let raised = c
        .request(
            "swarm.setBudget",
            json!({
                "swarmId": swarm_id,
                "budgetCny": 2.0,
                "changedBy": "operator-a",
                "reason": "approved top-up",
            }),
        )
        .unwrap();
    assert_eq!(raised["budgetCny"], 2.0);
    let resumed = c.request("task.get", json!({"taskId": task_id})).unwrap();
    assert_eq!(resumed["task"]["status"], "assigned", "{resumed}");
    let events = c
        .request("audit.query", json!({"swarmId": swarm_id, "limit": 500}))
        .unwrap();
    let budget_event = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["kind"] == "swarm.budget_changed")
        .unwrap();
    assert_eq!(budget_event["payload"]["changedBy"], "operator-a");
    assert_eq!(budget_event["payload"]["reason"], "approved top-up");
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn task_directory_and_tool_requirements_filter_dispatch_members() {
    let t = common::TestRoot::new("governance-dir-tool-dispatch");
    let root = tango_swarm::paths::SwarmRoot::at(&t.path);
    let srv = tango_swarm::lifecycle::RunningServer::start(
        tango_swarm::lifecycle::ServerOptions::new(
            root.clone(),
            tango_swarm::config::SwarmConfig::default(),
        ),
    )
    .unwrap();
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": "grant eligibility", "autonomy": "guarded", "budgetCny": 10}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "member.add",
        json!({"swarmId": swarm_id, "role": "implementer", "name": "other-dir", "capabilities": ["code"], "allowedDirs": ["/tmp/other"], "allowedTools": ["git"]}),
    )
    .unwrap();
    let allowed = c
        .request(
            "member.add",
            json!({"swarmId": swarm_id, "role": "implementer", "name": "allowed", "capabilities": ["code"], "allowedDirs": ["/tmp/allowed"], "allowedTools": ["deploy"]}),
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
                "title": "needs dir and tool",
                "requiredCapabilities": ["code"],
                "requiredDirs": ["/tmp/allowed/sub"],
                "requiredTools": ["deploy"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({"taskId": task})).unwrap();
    assert_eq!(detail["task"]["assigneeMemberId"], allowed, "{detail}");
    assert_eq!(detail["task"]["requiredDirs"], json!(["/tmp/allowed/sub"]));
    assert_eq!(detail["task"]["requiredTools"], json!(["deploy"]));
    let blocked = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "unavailable grant",
                "requiredCapabilities": ["code"],
                "requiredDirs": ["/tmp/nowhere"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let blocked_detail = c.request("task.get", json!({"taskId": blocked})).unwrap();
    assert_eq!(blocked_detail["task"]["status"], "ready", "{blocked_detail}");
    assert_eq!(blocked_detail["task"]["assigneeMemberId"], serde_json::Value::Null);
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn interactive_task_preempts_background_dispatch_and_attached_member_is_explicit() {
    let t = common::TestRoot::new("governance-interactive-attach");
    let root = tango_swarm::paths::SwarmRoot::at(&t.path);
    let srv = tango_swarm::lifecycle::RunningServer::start(
        tango_swarm::lifecycle::ServerOptions::new(
            root.clone(),
            tango_swarm::config::SwarmConfig::default(),
        ),
    )
    .unwrap();
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": "interactive priority", "autonomy": "guarded", "budgetCny": 10}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let background = c
        .request(
            "task.create",
            json!({"swarmId": swarm_id, "title": "background", "priority": 10, "requiredCapabilities": ["code"]}),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let interactive = c
        .request(
            "task.create",
            json!({"swarmId": swarm_id, "title": "user interactive", "priority": 0, "interactive": true, "requiredCapabilities": ["code"]}),
        )
        .unwrap()["taskId"]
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
    let i_detail = c.request("task.get", json!({"taskId": interactive})).unwrap();
    let b_detail = c.request("task.get", json!({"taskId": background})).unwrap();
    assert_eq!(i_detail["task"]["status"], "assigned", "i={i_detail} b={b_detail}");
    assert_eq!(i_detail["task"]["assigneeMemberId"], member);
    assert_eq!(i_detail["task"]["interactive"], true);
    assert_ne!(b_detail["task"]["status"], "assigned", "{b_detail}");

    // Attached sessions require an explicit sessionId and explicit limited delegation.
    let missing = c
        .request("member.attach", json!({"swarmId": swarm_id, "role": "implementer"}))
        .unwrap_err();
    assert_eq!(missing.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    let attached = c
        .request(
            "member.attach",
            json!({
                "swarmId": swarm_id,
                "sessionId": "sess-host-1",
                "role": "reviewer",
                "name": "attached-reviewer",
                "capabilities": ["review"],
            }),
        )
        .unwrap();
    assert_eq!(attached["kind"], "attached");
    assert_eq!(attached["permissionsInherited"], false);
    let events = c
        .request("audit.query", json!({"swarmId": swarm_id, "limit": 500}))
        .unwrap();
    let attached_event = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "member.attached")
        .expect("member.attached event");
    assert_eq!(attached_event["payload"]["inheritsSessionPermissions"], false);
    assert_eq!(attached_event["payload"]["delegated"]["capabilities"], json!(["review"]));
    assert_eq!(attached_event["payload"]["delegated"]["allowedDirs"], json!([]));
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn swarm_action_kind_authorization_is_scoped_per_swarm_and_inherited_as_a_ceiling() {
    let t = TestRoot::new("gov-swarm-actions");
    let root = SwarmRoot::at(&t.path);
    let _srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let team_a = c
        .request(
            "swarm.create",
            json!({
                "goal": "team A sends mail",
                "autonomy": "guarded",
                "budgetCny": 5,
                "allowedActionKinds": ["email.send", "repo.read"],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let team_b = c
        .request(
            "swarm.create",
            json!({
                "goal": "team B has the same template but no mail authorization",
                "autonomy": "guarded",
                "budgetCny": 5,
                "allowedActionKinds": ["repo.read"],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("swarm.get", json!({ "swarmId": team_a })).unwrap();
    assert_eq!(detail["swarm"]["allowedActionKinds"], json!(["email.send", "repo.read"]));

    let a_mail = c
        .request(
            "action.begin",
            json!({"swarmId": team_a, "actor": "worker-a", "actionKind": "email.send", "risk": "idempotent_write"}),
        )
        .unwrap();
    assert_eq!(a_mail["denied"], false);
    let b_mail = c
        .request(
            "action.begin",
            json!({"swarmId": team_b, "actor": "worker-b", "actionKind": "email.send", "risk": "idempotent_write"}),
        )
        .unwrap();
    assert_eq!(b_mail["denied"], true);
    assert_eq!(b_mail["policyRule"], "swarm-scope");
    let audit = c.request("audit.query", json!({"swarmId": team_b, "limit": 100})).unwrap();
    assert!(audit["events"].as_array().unwrap().iter().any(|event| {
        event["kind"] == "action.denied"
            && event["payload"]["reason"] == "actionKind is not authorized for this swarm"
    }));

    // A delegated child cannot claim a kind outside the parent's authorization.
    let too_wide = c
        .request(
            "swarm.create",
            json!({
                "goal": "delegated child",
                "autonomy": "guarded",
                "budgetCny": 1,
                "parentSwarmId": team_a,
                "allowedActionKinds": ["email.delete"],
            }),
        )
        .unwrap_err();
    assert_eq!(too_wide.code, tango_swarm::protocol::ErrorCode::Conflict);
    let child = c
        .request(
            "swarm.create",
            json!({
                "goal": "delegated child with scoped mail",
                "autonomy": "guarded",
                "budgetCny": 1,
                "parentSwarmId": team_a,
                "allowedActionKinds": ["email.send"],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let child_mail = c
        .request(
            "action.begin",
            json!({"swarmId": child, "actor": "worker-c", "actionKind": "email.send", "risk": "idempotent_write"}),
        )
        .unwrap();
    assert_eq!(child_mail["denied"], false);
    let child_read = c
        .request(
            "action.begin",
            json!({"swarmId": child, "actor": "worker-c", "actionKind": "repo.read", "risk": "read_only"}),
        )
        .unwrap();
    assert_eq!(child_read["denied"], true);

    c.request("runtime.shutdown", json!({"graceMs": 500})).unwrap();
    _srv.wait().unwrap();
}
