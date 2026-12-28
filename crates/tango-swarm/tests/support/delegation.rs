mod common;
use common::{wait_until, TestRoot};
use serde_json::{json, Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::protocol::{ErrorCode, PROTOCOL_VERSION};
use tango_swarm::store::migrations::{Migration, MIGRATIONS};
use tango_swarm::store::Store;
use tango_swarm::upgrade::{
    prepare_upgrade, read_state, run_pending_boot, BootUpgradeResult, UpgradeError, UpgradePhase,
};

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

fn seed_v8_nested_costs(root: &SwarmRoot) {
    root.ensure_dirs().unwrap();
    let mut store = Store::open(&root.db_path(), 8).unwrap();
    store.migrate_with(&MIGRATIONS[..8]).unwrap();
    assert_eq!(store.schema_version().unwrap(), 8);
    let conn = store.connection();
    let insert_swarm = |id: &str, parent: Option<&str>, depth: i64, budget: f64, spent: f64| {
        conn.execute(
            "INSERT INTO swarms(id,goal,autonomy,state,budget_cny,spent_cny,recursion_depth,\
             parent_swarm_id,created_at_ms,updated_at_ms) \
             VALUES(?1,?1,'guarded','running',?2,?3,?4,?5,100,100)",
            rusqlite::params![id, budget, spent, depth, parent],
        )
        .unwrap();
    };
    insert_swarm("s-root", None, 0, 100.0, 1.5);
    insert_swarm("s-child", Some("s-root"), 1, 50.0, 2.5);
    insert_swarm("s-leaf", Some("s-child"), 2, 20.0, 4.0);
    for (swarm, amount) in [("s-root", 1.5), ("s-child", 2.5), ("s-leaf", 4.0)] {
        conn.execute(
            "INSERT INTO resource_usage(swarm_id,kind,amount,unit,at_ms) VALUES(?1,'model',?2,'CNY',100)",
            rusqlite::params![swarm, amount],
        )
        .unwrap();
    }
}

#[test]
fn migration_v8_to_v9_rolls_up_existing_nested_costs() {
    let t = TestRoot::new("delegation-v8-migrate");
    let root = SwarmRoot::at(&t.path);
    seed_v8_nested_costs(&root);
    prepare_upgrade(&root, "0.4.0", true, 500, "0.3.0", 8).unwrap();
    let outcome = run_pending_boot(
        &root,
        "0.4.0",
        PROTOCOL_VERSION,
        &[PROTOCOL_VERSION],
        MIGRATIONS,
        600,
    )
    .unwrap()
    .expect("pending upgrade handled");
    assert_eq!(outcome.result, BootUpgradeResult::Migrated);
    tango_swarm::upgrade::complete_boot(&root, "0.4.0", 650).unwrap();
    let db = Store::open_readonly(&root.db_path()).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        tango_swarm::store::migrations::SCHEMA_VERSION_LATEST
    );
    let costs = |id: &str| -> (f64, f64) {
        db.query_row(
            "SELECT direct_spent_cny,spent_cny FROM swarms WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };
    assert_eq!(costs("s-root"), (1.5, 8.0));
    assert_eq!(costs("s-child"), (2.5, 6.5));
    assert_eq!(costs("s-leaf"), (4.0, 4.0));
    drop(db);
    let _srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let status = c
        .request("budget.status", json!({ "swarmId": "s-root" }))
        .unwrap();
    assert_eq!(status["spentCny"], 8.0);
    assert_eq!(status["descendantSpentCny"], 6.5);
}

#[test]
fn failed_v8_to_v9_migration_rolls_back_to_v8_with_original_costs() {
    let t = TestRoot::new("delegation-v8-rollback");
    let root = SwarmRoot::at(&t.path);
    seed_v8_nested_costs(&root);
    prepare_upgrade(&root, "0.4.0", true, 500, "0.3.0", 8).unwrap();
    let mut migrations: Vec<Migration> = MIGRATIONS[..8].to_vec();
    migrations.push(Migration {
        version: 9,
        name: "009_bad",
        sql: "CREATE TABLE broken (",
    });
    let err = run_pending_boot(
        &root,
        "0.4.0",
        PROTOCOL_VERSION,
        &[PROTOCOL_VERSION],
        &migrations,
        600,
    )
    .unwrap_err();
    assert!(matches!(err, UpgradeError::MigrationFailed { .. }), "{err:?}");
    let db = Store::open_readonly(&root.db_path()).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        8
    );
    let has_direct: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('swarms') WHERE name='direct_spent_cny'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(has_direct, 0);
    for (id, spent) in [("s-root", 1.5), ("s-child", 2.5), ("s-leaf", 4.0)] {
        let got: f64 = db
            .query_row(
                "SELECT spent_cny FROM swarms WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(got, spent);
    }
    drop(db);
    let state = read_state(&root).unwrap().unwrap();
    assert_eq!(state.phase, UpgradePhase::RolledBack);
}

#[test]
fn expired_delegation_subtree_cannot_resume_or_charge_after_reservation_release() {
    let t = TestRoot::new("delegation-expired-resume");
    let root = SwarmRoot::at(&t.path);
    let _srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let create = |parent: &Value, budget, deadline: Option<i64>| {
        let mut params = json!({
            "goal": "nested", "autonomy": "guarded", "autoTeam": false,
            "budgetCny": budget, "parentSwarmId": parent,
        });
        if let Some(deadline) = deadline {
            params["deadlineAtMs"] = json!(deadline);
        }
        c.request("swarm.create", params)
    };
    let root_id = create(&Value::Null, 20, None).unwrap()["swarmId"].clone();
    let deadline = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        + 500;
    let child_id = create(&root_id, 10, Some(deadline)).unwrap()["swarmId"].clone();
    let grandchild_id = create(&child_id, 5, None).unwrap()["swarmId"].clone();
    let paused = c
        .request("swarm.pause", json!({ "swarmId": root_id }))
        .unwrap();
    assert_eq!(paused["cascadedSwarmIds"].as_array().unwrap().len(), 2);
    assert!(wait_until(
        || event_kinds(&c, root_id.as_str().unwrap())
            .iter()
            .any(|k| k == "delegation.expired"),
        Duration::from_secs(5),
    ));
    let status = c
        .request("budget.status", json!({ "swarmId": root_id }))
        .unwrap();
    assert_eq!(status["reservedBudgetCny"], 0.0);
    assert_eq!(status["unreservedCny"], 20.0);

    let resumed = c
        .request("swarm.resume", json!({ "swarmId": root_id }))
        .unwrap();
    assert_eq!(resumed["state"], "running");
    assert_eq!(resumed["cascadedSwarmIds"], json!([]));
    for id in [&child_id, &grandchild_id] {
        assert_eq!(
            c.request("swarm.get", json!({ "swarmId": id })).unwrap()["swarm"]["state"],
            "paused"
        );
        assert_eq!(
            c.request("swarm.resume", json!({ "swarmId": id }))
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
        assert_eq!(
            c.request("cost.record", json!({ "swarmId": id, "amountCny": 1 }))
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
    }
    // The released reservation can be safely reallocated to a fresh delegation.
    let replacement = create(&root_id, 20, None).unwrap();
    assert_eq!(
        replacement["template"], Value::Null,
        "replacement delegation should be created"
    );
    assert_eq!(
        c.request("cost.record", json!({ "swarmId": child_id, "amountCny": 1 }))
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    let final_status = c
        .request("budget.status", json!({ "swarmId": root_id }))
        .unwrap();
    assert_eq!(final_status["spentCny"], 0.0);
    assert_eq!(final_status["reservedBudgetCny"], 20.0);
}

#[test]
fn cost_charge_rejected_under_terminal_or_overbudget_ancestor() {
    let t = TestRoot::new("delegation-ancestor-cost");
    let root = SwarmRoot::at(&t.path);
    let _srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let create_child = |parent: &Value, budget| {
        c.request(
            "swarm.create",
            json!({
                "goal": "child", "autonomy": "guarded", "autoTeam": false,
                "budgetCny": budget, "parentSwarmId": parent,
            }),
        )
        .unwrap()["swarmId"]
            .clone()
    };
    let terminal_root = c
        .request(
            "swarm.create",
            json!({ "goal": "terminal root", "autonomy": "guarded", "autoTeam": false, "budgetCny": 20 }),
        )
        .unwrap()["swarmId"]
        .clone();
    let terminal_child = create_child(&terminal_root, 10);
    c.request("swarm.cancel", json!({ "swarmId": terminal_root }))
        .unwrap();
    assert_eq!(
        c.request("swarm.get", json!({ "swarmId": terminal_child })).unwrap()["swarm"]["state"],
        "running"
    );
    assert_eq!(
        c.request("cost.record", json!({ "swarmId": terminal_child, "amountCny": 1 }))
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );

    let budget_root = c
        .request(
            "swarm.create",
            json!({ "goal": "budget root", "autonomy": "guarded", "autoTeam": false, "budgetCny": 10 }),
        )
        .unwrap()["swarmId"]
        .clone();
    let budget_child = create_child(&budget_root, 10);
    // Simulate a lowered/inconsistent ancestor cap: the child's own allocation still fits,
    // but no charge may push any ancestor past its hard budget.
    let db = rusqlite::Connection::open(root.db_path()).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute(
        "UPDATE swarms SET budget_cny=3 WHERE id=?1",
        rusqlite::params![budget_root.as_str()],
    )
    .unwrap();
    assert_eq!(
        c.request("cost.record", json!({ "swarmId": budget_child, "amountCny": 4 }))
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    c.request("cost.record", json!({ "swarmId": budget_child, "amountCny": 2 }))
        .unwrap();
    assert_eq!(
        c.request("cost.record", json!({ "swarmId": budget_child, "amountCny": 2 }))
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    let status = c
        .request("budget.status", json!({ "swarmId": budget_root }))
        .unwrap();
    assert_eq!(status["spentCny"], 2.0);
}

#[test]
fn rejecting_delegation_releases_nested_reservations_and_cancels_descendants() {
    let t = TestRoot::new("delegation-nested-reject");
    let root = SwarmRoot::at(&t.path);
    let _srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let create = |parent: &Value, budget| {
        c.request(
            "swarm.create",
            json!({
                "goal": "nested", "autonomy": "guarded", "autoTeam": false,
                "budgetCny": budget, "parentSwarmId": parent,
            }),
        )
        .unwrap()["swarmId"]
            .clone()
    };
    let p = c
        .request(
            "swarm.create",
            json!({ "goal": "parent", "autonomy": "guarded", "autoTeam": false, "budgetCny": 50 }),
        )
        .unwrap()["swarmId"]
        .clone();
    let child = create(&p, 20);
    let grandchild = create(&child, 10);
    let leaf = create(&grandchild, 5);
    let top = c.request("delegation.list", json!({ "swarmId": p })).unwrap();
    let top_id = top["delegations"][0]["delegationId"].clone();
    c.request(
        "delegation.decide",
        json!({ "delegationId": top_id, "decision": "reject", "reason": "not needed" }),
    )
    .unwrap();
    for (id, budget) in [(&child, 20.0), (&grandchild, 10.0), (&leaf, 5.0)] {
        let st = c
            .request("budget.status", json!({ "swarmId": id }))
            .unwrap();
        assert_eq!(st["reservedBudgetCny"], 0.0, "reservation leaked on {id}");
        assert_eq!(st["unreservedCny"], budget);
    }
    let nested = c.request("delegation.list", json!({})).unwrap();
    let rows = nested["delegations"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let mut statuses = Vec::new();
    for row in rows {
        statuses.push(row["status"].as_str().unwrap().to_string());
    }
    assert!(statuses.iter().all(|status| status == "rejected"), "{statuses:?}");
}
