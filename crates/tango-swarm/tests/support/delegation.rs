mod common;
use common::{wait_until, TestRoot};
use serde_json::{json, Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::protocol::ErrorCode;

fn event_kinds(c: &Client, swarm_id: &str) -> Vec<String> {
    c.request("audit.query", json!({ "swarmId": swarm_id, "limit": 500 }))
        .unwrap()["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn delegation_lineage_budget_ceiling_pause_and_parent_acceptance() {
    let t = TestRoot::new("delegation");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();

    let parent = c
        .request(
            "swarm.create",
            json!({
                "goal": "parent delivery",
                "autonomy": "guarded",
                "templateId": "software-delivery",
                "autoPlan": false,
                "budgetCny": 30,
                "allowedDirs": ["/tmp/project-a"],
                "allowedTools": ["read", "write"],
                "acceptance": [{"id": "p1", "text": "parent integrated"}],
            }),
        )
        .unwrap();
    let parent_id = parent["swarmId"].as_str().unwrap().to_string();
    let parent_member = parent["template"]["members"][0]["memberId"]
        .as_str()
        .unwrap()
        .to_string();

    // Requesting a capability outside the parent member union is rejected.
    let expanded = c
        .request(
            "swarm.create",
            json!({
                "goal": "expand beyond parent",
                "autonomy": "guarded",
                "parentSwarmId": parent_id,
                "autoTeam": false,
                "budgetCny": 5,
                "allowedCapabilities": ["deploy-prod"],
            }),
        )
        .unwrap_err();
    assert_eq!(expanded.code, ErrorCode::Conflict);

    // Delegating without an explicit budget or beyond remaining budget fails.
    let missing_budget = c
        .request(
            "swarm.create",
            json!({
                "goal": "no budget",
                "autonomy": "guarded",
                "parentSwarmId": parent_id,
            }),
        )
        .unwrap_err();
    assert_eq!(missing_budget.code, ErrorCode::InvalidRequest);
    let over_budget = c
        .request(
            "swarm.create",
            json!({
                "goal": "too expensive",
                "autonomy": "guarded",
                "parentSwarmId": parent_id,
                "autoTeam": false,
                "budgetCny": 31,
            }),
        )
        .unwrap_err();
    assert_eq!(over_budget.code, ErrorCode::Conflict);

    let child = c
        .request(
            "swarm.create",
            json!({
                "goal": "child module",
                "autonomy": "guarded",
                "parentSwarmId": parent_id,
                "autoTeam": false,
                "budgetCny": 10,
                "acceptance": [{"id": "c1", "text": "module tested"}],
            }),
        )
        .unwrap();
    let child_id = child["swarmId"].as_str().unwrap().to_string();
    assert_eq!(child["template"], Value::Null);
    let sw = c
        .request("swarm.get", json!({ "swarmId": child_id }))
        .unwrap();
    assert_eq!(sw["swarm"]["parentSwarmId"], parent_id);
    assert_eq!(sw["swarm"]["recursionDepth"], 1);
    assert_eq!(sw["swarm"]["projectRoot"], Value::Null);

    // Inherited ceilings flow down the lineage and reject grant expansion.
    let child_member = c
        .request(
            "member.add",
            json!({
                "swarmId": child_id,
                "role": "implementer",
                "name": "worker",
                "capabilities": ["code"],
                "allowedDirs": ["/tmp/project-a"],
                "allowedTools": ["read"],
            }),
        )
        .unwrap();
    let child_member_id = child_member["memberId"].as_str().unwrap().to_string();
    let extra_dir = c
        .request(
            "member.grant",
            json!({
                "memberId": child_member_id,
                "allowedDirs": ["/etc"],
            }),
        )
        .unwrap_err();
    assert_eq!(extra_dir.code, ErrorCode::Conflict);
    let extra_cap = c
        .request(
            "member.grant",
            json!({
                "memberId": child_member_id,
                "capabilities": ["deploy-prod"],
            }),
        )
        .unwrap_err();
    assert_eq!(extra_cap.code, ErrorCode::Conflict);

    // Child budget cannot exceed the parent delegation allocation.
    let bad_budget = c
        .request(
            "swarm.setBudget",
            json!({ "swarmId": child_id, "budgetCny": 11 }),
        )
        .unwrap_err();
    assert_eq!(bad_budget.code, ErrorCode::Conflict);
    c.request(
        "swarm.setBudget",
        json!({ "swarmId": child_id, "budgetCny": 8 }),
    )
    .unwrap();

    // Parent budget accounts for the active reservation and only charges once in the ledger.
    let status = c
        .request("budget.status", json!({ "swarmId": parent_id }))
        .unwrap();
    assert_eq!(status["reservedBudgetCny"], 10.0);
    assert_eq!(status["unreservedCny"], 20.0);
    c.request(
        "cost.record",
        json!({ "swarmId": child_id, "amountCny": 2.5, "memberId": child_member_id }),
    )
    .unwrap();
    let parent_status = c
        .request("budget.status", json!({ "swarmId": parent_id }))
        .unwrap();
    assert_eq!(parent_status["spentCny"], 2.5);
    assert_eq!(parent_status["reservedBudgetCny"], 7.5);
    assert_eq!(parent_status["unreservedCny"], 20.0);
    assert_eq!(parent_status["descendantSpentCny"], 2.5);
    let child_status = c
        .request("budget.status", json!({ "swarmId": child_id }))
        .unwrap();
    assert_eq!(child_status["spentCny"], 2.5);
    assert_eq!(child_status["delegatedBudgetCny"], 10.0);

    // Parent acceptance alone cannot complete while the child delegation remains open.
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": parent_id,
            "criterionId": "p1",
            "status": "satisfied",
            "evaluatedBy": "reviewer",
        }),
    )
    .unwrap();
    let still_running = c
        .request("swarm.get", json!({ "swarmId": parent_id }))
        .unwrap();
    assert_eq!(still_running["swarm"]["state"], "running");

    // Pausing the parent cascades safe pause to descendants and blocks new tasks.
    let paused = c
        .request("swarm.pause", json!({ "swarmId": parent_id }))
        .unwrap();
    assert_eq!(paused["cascadedSwarmIds"], json!([child_id]));
    let child_paused = c
        .request("swarm.get", json!({ "swarmId": child_id }))
        .unwrap();
    assert_eq!(child_paused["swarm"]["state"], "paused");
    let blocked_task = c
        .request(
            "task.create",
            json!({ "swarmId": child_id, "title": "should not be created" }),
        )
        .unwrap_err();
    assert_eq!(blocked_task.code, ErrorCode::Conflict);
    let blocked_delegate = c
        .request(
            "swarm.create",
            json!({
                "goal": "blocked under paused parent",
                "autonomy": "guarded",
                "parentSwarmId": child_id,
                "autoTeam": false,
                "budgetCny": 1,
            }),
        )
        .unwrap_err();
    assert_eq!(blocked_delegate.code, ErrorCode::Conflict);
    let resumed = c
        .request("swarm.resume", json!({ "swarmId": parent_id }))
        .unwrap();
    assert_eq!(resumed["cascadedSwarmIds"], json!([child_id]));

    // Child completion does not complete the parent until the parent accepts the result.
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": child_id,
            "criterionId": "c1",
            "status": "satisfied",
            "evaluatedBy": "reviewer",
        }),
    )
    .unwrap();
    let child_done = c
        .request("swarm.get", json!({ "swarmId": child_id }))
        .unwrap();
    assert_eq!(child_done["swarm"]["state"], "completed");
    let parent_wait = c
        .request("swarm.get", json!({ "swarmId": parent_id }))
        .unwrap();
    assert_eq!(parent_wait["swarm"]["state"], "running");

    let lineage = c
        .request("delegation.lineage", json!({ "swarmId": child_id }))
        .unwrap();
    assert_eq!(lineage["depth"], 1);
    assert_eq!(lineage["lineage"].as_array().unwrap().len(), 2);
    assert_eq!(lineage["lineage"][0]["swarmId"], parent_id);
    assert_eq!(lineage["lineage"][1]["delegationId"].is_string(), true);
    let list = c
        .request("delegation.list", json!({ "swarmId": parent_id }))
        .unwrap();
    assert_eq!(list["delegations"].as_array().unwrap().len(), 1);
    let delegation_id = list["delegations"][0]["delegationId"]
        .as_str()
        .unwrap()
        .to_string();

    let wrong_member = c
        .request(
            "delegation.decide",
            json!({
                "delegationId": delegation_id,
                "decision": "accept",
                "decidedByMemberId": child_member_id,
            }),
        )
        .unwrap_err();
    assert_eq!(wrong_member.code, ErrorCode::Conflict);

    let accepted = c
        .request(
            "delegation.decide",
            json!({
                "delegationId": delegation_id,
                "decision": "accept",
                "decidedByMemberId": parent_member,
                "summary": "verified integration",
            }),
        )
        .unwrap();
    assert_eq!(accepted["status"], "returned");
    let parent_done = c
        .request("swarm.get", json!({ "swarmId": parent_id }))
        .unwrap();
    assert_eq!(parent_done["swarm"]["state"], "completed");
    let kinds = event_kinds(&c, &parent_id);
    assert!(kinds.iter().any(|k| k == "delegation.created"));
    assert!(kinds.iter().any(|k| k == "delegation.accepted"));
}

#[test]
fn nested_spend_survives_rejection_and_cannot_be_reallocated() {
    let t = TestRoot::new("nested-spend");
    let root = SwarmRoot::at(&t.path);
    let _srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let create = |parent: Value, budget| c.request("swarm.create", json!({"goal":"nested", "autonomy":"guarded", "autoTeam":false,"budgetCny":budget,"parentSwarmId":parent}));
    let p = create(Value::Null,10).unwrap()["swarmId"].clone();
    let child = create(p.clone(),10).unwrap()["swarmId"].clone();
    let leaf = create(child.clone(),9).unwrap()["swarmId"].clone();
    let charge = |id:&Value,n| c.request("cost.record",json!({"swarmId":id,"amountCny":n}));
    let status = || c.request("budget.status",json!({"swarmId":p})).unwrap();
    charge(&leaf,8).unwrap();
    let s = status();
    assert_eq!(s["spentCny"],8.0);
    assert_eq!(s["descendantSpentCny"],8.0);
    assert_eq!(s["reservedBudgetCny"],2.0);
    assert_eq!(s["unreservedCny"],0.0);
    c.request("swarm.setBudget",json!({"swarmId":p,"budgetCny":10})).unwrap();
    assert_eq!(charge(&p,1).unwrap_err().code,ErrorCode::Conflict);
    let d = c.request("delegation.list",json!({"swarmId":p})).unwrap();
    c.request("delegation.decide",json!({"delegationId":d["delegations"][0]["delegationId"],"decision":"reject"})).unwrap();
    for id in [&child,&leaf] {
        assert_eq!(c.request("swarm.get",json!({"swarmId":id})).unwrap()["swarm"]["state"],"cancelled");
        assert_eq!(charge(id,1).unwrap_err().code,ErrorCode::Conflict);
    }
    assert_eq!(status()["unreservedCny"],2.0);
    assert_eq!(create(p.clone(),3).unwrap_err().code,ErrorCode::Conflict);
    assert_eq!(charge(&p,3).unwrap_err().code,ErrorCode::Conflict);
    charge(&p,2).unwrap();
    assert_eq!(status()["spentCny"],10.0);
    let db = rusqlite::Connection::open(root.db_path()).unwrap();
    let usage:(i64,f64)=db.query_row("SELECT count(*),sum(amount) FROM resource_usage",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
    assert_eq!(usage,(2,10.0));
}

#[test]
fn delegation_rework_and_hard_depth_limit_and_deadline_sweep() {
    let t = TestRoot::new("delegation-depth");
    let root = SwarmRoot::at(&t.path);
    let mut cfg = SwarmConfig::default();
    cfg.max_recursion_depth = 2;
    let _srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();

    let root_create = c
        .request(
            "swarm.create",
            json!({
                "goal": "root",
                "autonomy": "guarded",
                "autoTeam": false,
                "budgetCny": 100,
                "acceptance": [{"id": "r1", "text": "root"}],
            }),
        )
        .unwrap();
    let root_id = root_create["swarmId"].as_str().unwrap().to_string();

    // Depth 1 -> depth 2 allowed by config; depth 3 is rejected.
    let d1 = c
        .request(
            "swarm.create",
            json!({
                "goal": "depth one",
                "autonomy": "guarded",
                "parentSwarmId": root_id,
                "autoTeam": false,
                "budgetCny": 20,
                "allowedCapabilities": ["code"],
                "acceptance": [{"id": "d1", "text": "done"}],
            }),
        )
        .unwrap();
    let d1_id = d1["swarmId"].as_str().unwrap().to_string();
    let d2 = c
        .request(
            "swarm.create",
            json!({
                "goal": "depth two",
                "autonomy": "guarded",
                "parentSwarmId": d1_id,
                "autoTeam": false,
                "budgetCny": 5,
                "acceptance": [{"id": "d2", "text": "done"}],
            }),
        )
        .unwrap();
    let d2_id = d2["swarmId"].as_str().unwrap().to_string();
    assert_eq!(
        c.request("swarm.get", json!({ "swarmId": d2_id })).unwrap()["swarm"]["recursionDepth"],
        2
    );
    let too_deep = c
        .request(
            "swarm.create",
            json!({
                "goal": "depth three",
                "autonomy": "guarded",
                "parentSwarmId": d2_id,
                "autoTeam": false,
                "budgetCny": 1,
            }),
        )
        .unwrap_err();
    assert_eq!(too_deep.code, ErrorCode::Conflict);

    // Nested capabilities inherited from the root delegation ceiling.
    let expand = c
        .request(
            "swarm.create",
            json!({
                "goal": "depth two expanded",
                "autonomy": "guarded",
                "parentSwarmId": d1_id,
                "autoTeam": false,
                "budgetCny": 1,
                "allowedCapabilities": ["deploy-prod"],
            }),
        )
        .unwrap_err();
    assert_eq!(expand.code, ErrorCode::Conflict);

    // Completing depth-two lets depth-one request rework, creating a fresh task.
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": d2_id,
            "criterionId": "d2",
            "status": "satisfied",
            "evaluatedBy": "user",
        }),
    )
    .unwrap();
    let delegation = c
        .request("delegation.list", json!({ "swarmId": d2_id }))
        .unwrap();
    let delegation_id = delegation["delegations"][0]["delegationId"]
        .as_str()
        .unwrap()
        .to_string();
    let reworked = c
        .request(
            "delegation.decide",
            json!({
                "delegationId": delegation_id,
                "decision": "rework",
                "decidedBy": "user",
                "reason": "integration test fails",
            }),
        )
        .unwrap();
    assert_eq!(reworked["status"], "rework");
    assert_eq!(
        c.request("swarm.get", json!({ "swarmId": d2_id })).unwrap()["swarm"]["state"],
        "running"
    );
    let tasks = c.request("task.list", json!({ "swarmId": d2_id })).unwrap();
    assert_eq!(tasks["tasks"].as_array().unwrap().len(), 1);
    assert!(tasks["tasks"][0]["title"]
        .as_str()
        .unwrap()
        .contains("Rework requested by parent"));

    // A deadline in the near future triggers maintenance expiry and safe pause.
    let deadline = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        + 300;
    c.request(
        "swarm.create",
        json!({
            "goal": "deadline child",
            "autonomy": "guarded",
            "parentSwarmId": d1_id,
            "autoTeam": false,
            "budgetCny": 2,
            "deadlineAtMs": deadline,
        }),
    )
    .unwrap();
    assert!(wait_until(
        || event_kinds(&c, &d1_id)
            .iter()
            .any(|k| k == "delegation.expired"),
        Duration::from_secs(5),
    ));
}
