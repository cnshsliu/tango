mod common;
use common::{wait_until, TestRoot};
use serde_json::{json, Value};
use std::time::Duration;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::protocol::ErrorCode;

fn start(tag: &str, global: u64) -> (TestRoot, Client) {
    let t = TestRoot::new(tag);
    let root = SwarmRoot::at(&t.path);
    let mut cfg = SwarmConfig::default();
    cfg.global_max_concurrency = global;
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();
    std::mem::forget(srv); // test process ends with server; temp root drops after
    (t, c)
}

fn create_swarm(c: &Client, goal: &str, concurrency: i64) -> String {
    c.request(
        "swarm.create",
        json!({
            "goal": goal,
            "autonomy": "guarded",
            "budgetCny": 100,
            "maxConcurrency": concurrency,
        }),
    )
    .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string()
}

fn add_member(c: &Client, swarm_id: &str, name: &str) -> String {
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
        .to_string()
}

fn add_task(c: &Client, swarm_id: &str, title: &str) -> String {
    c.request(
        "task.create",
        json!({
            "swarmId": swarm_id,
            "title": title,
            "requiredCapabilities": ["code"],
        }),
    )
    .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn local_quota_blocks_each_dimension_and_recovers() {
    let (_root, c) = start("quota", 0);
    let s = create_swarm(&c, "quota", 4);
    add_member(&c, &s, "one");
    add_member(&c, &s, "two");
    c.request(
        "resource.setQuota",
        json!({"cpuCores":2,"memoryMb":128,"gpuCount":1}),
    )
    .unwrap();
    let demand = |title: &str| json!({"swarmId":s,"title":title,"cpu":2,"memoryMb":128,"gpu":1,"requiredCapabilities":["code"]});
    let mut invalid = demand("bad");
    invalid["gpu"] = json!(-1);
    assert!(c.request("task.create", invalid).is_err());
    let first = c.request("task.create", demand("first")).unwrap()["taskId"].clone();
    let second = c.request("task.create", demand("second")).unwrap()["taskId"].clone();
    let status =
        || c.request("task.get", json!({"taskId":second})).unwrap()["task"]["status"].clone();
    assert_eq!(status(), "ready");
    let ledger = c.request("resource.quotas", json!({})).unwrap();
    for dim in ledger["resources"].as_array().unwrap() {
        assert_eq!(dim["reserved"], dim["quota"]);
    }
    for change in [json!({"cpuCores":4}), json!({"memoryMb":256})] {
        c.request("resource.setQuota", change).unwrap();
        assert_eq!(status(), "ready");
    }
    complete_assigned(&c, first.as_str().unwrap());
    assert!(wait_until(
        || status() == "assigned",
        Duration::from_secs(3)
    ));
    complete_assigned(&c, second.as_str().unwrap());
    assert_eq!(
        c.request("resource.quotas", json!({})).unwrap()["activeLeases"],
        0
    );
}

fn complete_assigned(c: &Client, task_id: &str) {
    let task = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let lease_id = task["task"]["leaseId"].as_str().unwrap().to_string();
    let token = task["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["leaseId"] == lease_id.as_str())
        .unwrap()["fencingToken"]
        .as_i64()
        .unwrap();
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_id,
            "leaseId": lease_id,
            "fencingToken": token,
            "kind": "patch",
            "summary": "done",
            "evidence": {"tests": "pass"},
        }),
    )
    .unwrap();
    c.request(
        "task.complete",
        json!({ "leaseId": lease_id, "fencingToken": token }),
    )
    .unwrap();
}

fn active_tasks(c: &Client, swarms: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for swarm in swarms {
        let rows = c.request("task.list", json!({ "swarmId": swarm })).unwrap()["tasks"]
            .as_array()
            .unwrap()
            .clone();
        for row in rows {
            if matches!(row["status"].as_str(), Some("assigned" | "in_progress")) {
                out.push((row["taskId"].as_str().unwrap().to_string(), swarm.clone()));
            }
        }
    }
    out
}

#[test]
fn runtime_concurrency_can_be_lowered_and_raised_with_pressure_and_queue_evidence() {
    let (_t, c) = start("runtime-concurrency", 2);
    let a = create_swarm(&c, "swarm a", 4);
    add_member(&c, &a, "a1");
    add_member(&c, &a, "a2");
    let promotion_tasks: Vec<String> = ["a-t1", "a-t2", "a-t3"]
        .iter()
        .map(|title| add_task(&c, &a, title))
        .collect();
    let b = create_swarm(&c, "swarm b", 1);
    add_member(&c, &b, "b1");
    let b_task = add_task(&c, &b, "b-t1");
    let swarms = vec![a.clone(), b.clone()];
    assert!(wait_until(
        || active_tasks(&c, &swarms).len() == 2,
        Duration::from_secs(8)
    ));
    // Runtime-wide capacity is never exceeded even though swarm A allows 4.
    let status = c.request("resource.status", json!({})).unwrap();
    assert_eq!(status["globalMaxConcurrency"], 2);
    assert_eq!(status["activeLeases"], 2);
    assert_eq!(status["queuedTasks"], 2);
    assert_eq!(status["globalCapacityReached"], true);

    // Lowering below the active count records pressure and does not kill running leases.
    let lowered = c
        .request(
            "resource.setConcurrency",
            json!({ "globalMaxConcurrency": 1, "reason": "user priority change" }),
        )
        .unwrap();
    assert_eq!(lowered["globalMaxConcurrency"], 1);
    assert_eq!(lowered["beforeGlobalMaxConcurrency"], 2);
    assert_eq!(lowered["pressure"], true);
    let after_lower = c.request("resource.status", json!({})).unwrap();
    assert_eq!(after_lower["globalMaxConcurrency"], 1);
    assert_eq!(after_lower["activeLeases"], 2);
    let audit = c
        .request(
            "audit.query",
            json!({ "kind": "resource.pressure", "limit": 50 }),
        )
        .unwrap();
    assert!(audit["events"].as_array().unwrap().iter().any(|e| {
        e["payload"]["reason"] == "active_leases_exceed_new_limit"
            && e["payload"]["globalMaxConcurrency"] == 1
    }));

    // Completing one active task leaves one active; the queue stays blocked by the new cap.
    let active = active_tasks(&c, &swarms);
    complete_assigned(&c, &active[0].0);
    assert!(wait_until(
        || active_tasks(&c, &swarms).len() == 1,
        Duration::from_secs(5)
    ));
    std::thread::sleep(Duration::from_millis(350));
    assert_eq!(active_tasks(&c, &swarms).len(), 1);
    let still_blocked = c
        .request(
            "audit.query",
            json!({ "swarmId": a, "kind": "task.dispatch_waiting", "limit": 100 }),
        )
        .unwrap();
    assert!(!still_blocked["events"].as_array().unwrap().is_empty());

    // Raising capacity allows queued work (fair-share) to start immediately.
    c.request(
        "resource.setConcurrency",
        json!({ "globalMaxConcurrency": 2 }),
    )
    .unwrap();
    assert!(wait_until(
        || active_tasks(&c, &swarms).len() == 2,
        Duration::from_secs(8)
    ));
    // 0 means unlimited: remaining queued work dispatches.
    c.request(
        "resource.setConcurrency",
        json!({ "globalMaxConcurrency": 0 }),
    )
    .unwrap();
    assert!(wait_until(
        || active_tasks(&c, &swarms).len() >= 3,
        Duration::from_secs(8)
    ));
    let final_status = c.request("resource.status", json!({})).unwrap();
    assert_eq!(final_status["globalMaxConcurrency"], 0);
    assert_eq!(final_status["globalCapacityReached"], false);
    let _ = (&promotion_tasks, &b_task);

    let bad = c
        .request(
            "resource.setConcurrency",
            json!({ "globalMaxConcurrency": 10001 }),
        )
        .unwrap_err();
    assert_eq!(bad.code, ErrorCode::InvalidRequest);
    let kinds: Vec<String> = c
        .request("audit.query", json!({ "kind": "resource.*", "limit": 100 }))
        .unwrap()["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    assert!(
        kinds
            .iter()
            .filter(|k| *k == "resource.concurrency_changed")
            .count()
            >= 3
    );
    assert!(kinds.iter().any(|k| k == "resource.pressure"));
}

#[test]
fn per_swarm_concurrency_can_be_adjusted_without_killing_active_leases() {
    let (_t, c) = start("swarm-concurrency", 0);
    let swarm = create_swarm(&c, "limited swarm", 2);
    add_member(&c, &swarm, "m1");
    add_member(&c, &swarm, "m2");
    let t1 = add_task(&c, &swarm, "one");
    let t2 = add_task(&c, &swarm, "two");
    let t3 = add_task(&c, &swarm, "three");
    assert!(wait_until(
        || active_tasks(&c, std::slice::from_ref(&swarm)).len() == 2,
        Duration::from_secs(5)
    ));
    let lowered = c
        .request(
            "swarm.setConcurrency",
            json!({ "swarmId": swarm, "maxConcurrency": 1, "reason": "freeze extra slot" }),
        )
        .unwrap();
    assert_eq!(lowered["beforeMaxConcurrency"], 2);
    assert_eq!(lowered["maxConcurrency"], 1);
    assert_eq!(lowered["activeLeases"], 2);
    assert_eq!(lowered["pressure"], true);
    let audit = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm, "kind": "resource.pressure", "limit": 20 }),
        )
        .unwrap();
    assert!(audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| { e["payload"]["scope"] == "swarm" && e["payload"]["maxConcurrency"] == 1 }));

    let active = active_tasks(&c, std::slice::from_ref(&swarm));
    complete_assigned(&c, &active[0].0);
    assert!(wait_until(
        || active_tasks(&c, std::slice::from_ref(&swarm)).len() == 1,
        Duration::from_secs(5)
    ));
    std::thread::sleep(Duration::from_millis(300));
    // The third task must still wait because the swarm limit is now 1.
    let third = c.request("task.get", json!({ "taskId": t3 })).unwrap();
    assert_eq!(third["task"]["status"], "ready");
    let _ = (&t1, &t2);

    c.request(
        "swarm.setConcurrency",
        json!({ "swarmId": swarm, "maxConcurrency": 3 }),
    )
    .unwrap();
    assert!(wait_until(
        || active_tasks(&c, std::slice::from_ref(&swarm)).len() == 2,
        Duration::from_secs(5)
    ));
    let audit_kinds: Vec<String> = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm, "kind": "swarm.concurrency_changed", "limit": 50 }),
        )
        .unwrap()["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(audit_kinds.len(), 2);
    let zero = c
        .request(
            "swarm.setConcurrency",
            json!({ "swarmId": swarm, "maxConcurrency": 0 }),
        )
        .unwrap_err();
    assert_eq!(zero.code, ErrorCode::InvalidRequest);
    let _: Value = json!({});
}
