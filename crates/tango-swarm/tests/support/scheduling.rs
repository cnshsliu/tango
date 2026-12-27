mod common;
use common::{wait_until, TestRoot};
use serde_json::{json, Value};
use std::time::Duration;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn active_lease(detail: &Value) -> Option<(String, i64)> {
    detail["leases"].as_array()?.iter().find_map(|lease| {
        if lease["status"] == "active" {
            Some((
                lease["leaseId"].as_str()?.to_string(),
                lease["fencingToken"].as_i64()?,
            ))
        } else {
            None
        }
    })
}

fn complete_task(c: &Client, task_id: &str) {
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let (lease_id, token) = active_lease(&detail).expect("active lease");
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_id,
            "leaseId": lease_id,
            "fencingToken": token,
            "kind": "command",
            "summary": "scheduler test delivery",
            "evidence": {"selfCheck": "ok"},
        }),
    )
    .unwrap();
    let result = c
        .request(
            "task.complete",
            json!({ "leaseId": lease_id, "fencingToken": token }),
        )
        .unwrap();
    assert_eq!(result["status"], "completed");
}

#[test]
fn global_capacity_queues_tasks_and_fair_scheduler_serves_smaller_swarm() {
    let t = TestRoot::new("scheduling");
    let root = SwarmRoot::at(&t.path);
    let mut cfg = SwarmConfig::default();
    cfg.global_max_concurrency = 2;
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();

    let swarm_a = c
        .request(
            "swarm.create",
            json!({ "goal": "large team", "autonomy": "autonomous", "maxConcurrency": 4, "budgetCny": 30 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    for name in ["a1", "a2", "a3"] {
        c.request(
            "member.add",
            json!({ "swarmId": swarm_a, "role": "implementer", "name": name, "capabilities": ["code"] }),
        )
        .unwrap();
    }
    let mut tasks_a = Vec::new();
    for n in 0..3 {
        tasks_a.push(
            c.request(
                "task.create",
                json!({
                    "swarmId": swarm_a,
                    "title": format!("A task {n}"),
                    "risk": "low",
                    "requiredCapabilities": ["code"],
                    "priority": 10 - n,
                }),
            )
            .unwrap()["taskId"]
            .as_str()
            .unwrap()
            .to_string(),
        );
    }
    // An idle member is not enough while the runtime-wide cap is full.
    assert!(
        wait_until(
            || {
                c.request("resource.status", json!({}))
                    .map(|r| r["activeLeases"] == 2 && r["globalCapacityReached"] == true)
                    .unwrap_or(false)
            },
            Duration::from_secs(5)
        ),
        "large swarm did not fill the global capacity: status={} swarm={} tasks={}",
        c.request("resource.status", json!({})).unwrap(),
        c.request("swarm.get", json!({ "swarmId": swarm_a })).unwrap(),
        c.request("task.list", json!({ "swarmId": swarm_a })).unwrap()
    );
    let status = c.request("resource.status", json!({})).unwrap();
    assert_eq!(status["globalMaxConcurrency"], 2);
    assert_eq!(status["activeLeases"], 2);
    assert_eq!(status["queuedTasks"], 1);
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_a, "limit": 200 }))
        .unwrap();
    assert!(
        audit["events"].as_array().unwrap().iter().any(|e| {
            e["kind"] == "task.dispatch_waiting"
                && e["payload"]["reason"] == "global concurrency limit"
        }),
        "missing global-capacity queue event: {audit}"
    );

    // A smaller Swarm arrives while every global slot is occupied.
    let swarm_b = c
        .request(
            "swarm.create",
            json!({ "goal": "small team", "autonomy": "autonomous", "maxConcurrency": 2, "budgetCny": 20 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "member.add",
        json!({ "swarmId": swarm_b, "role": "implementer", "name": "b1", "capabilities": ["code"] }),
    )
    .unwrap();
    let task_b = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_b,
                "title": "B task",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    std::thread::sleep(Duration::from_millis(350));
    let queued_b = c.request("task.get", json!({ "taskId": task_b })).unwrap();
    assert_eq!(queued_b["task"]["status"], "ready");
    assert!(active_lease(&queued_b).is_none());
    assert_eq!(
        c.request("resource.status", json!({})).unwrap()["activeLeases"],
        2
    );

    // Freeing one slot lets the smaller Swarm (0 active vs large Swarm 1 active) go first.
    complete_task(&c, &tasks_a[0]);
    assert!(
        wait_until(
            || {
                c.request("task.get", json!({ "taskId": task_b }))
                    .map(|d| d["task"]["status"] == "assigned")
                    .unwrap_or(false)
            },
            Duration::from_secs(5)
        ),
        "fair scheduler did not dispatch the smaller swarm first"
    );
    let status = c.request("resource.status", json!({})).unwrap();
    assert_eq!(status["activeLeases"], 2);
    assert!(status["swarms"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["activeLeases"].as_i64().unwrap() <= 2));
    let pending_a = c.request("task.get", json!({ "taskId": tasks_a[2] })).unwrap();
    assert_eq!(pending_a["task"]["status"], "ready");

    // After B finishes, the remaining large-swarm task proceeds.
    complete_task(&c, &task_b);
    assert!(
        wait_until(
            || {
                c.request("task.get", json!({ "taskId": tasks_a[2] }))
                    .map(|d| d["task"]["status"] == "assigned")
                    .unwrap_or(false)
            },
            Duration::from_secs(5)
        ),
        "remaining task was not dispatched after capacity freed"
    );
    complete_task(&c, &tasks_a[1]);
    complete_task(&c, &tasks_a[2]);
    assert!(
        wait_until(
            || {
                c.request("resource.status", json!({}))
                    .map(|r| r["activeLeases"] == 0 && r["queuedTasks"] == 0)
                    .unwrap_or(false)
            },
            Duration::from_secs(5)
        ),
        "scheduler did not drain all leases"
    );

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
