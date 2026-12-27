mod common;
use common::{wait_until, TestRoot};
use serde_json::json;
use std::time::Duration;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

#[test]
fn expired_lease_is_recovered_with_new_attempt_and_fencing_token() {
    let t = TestRoot::new("lease-recovery");
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "recover crashed worker", "autonomy": "autonomous", "budgetCny": 20 }),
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
            "name": "crashy",
            "capabilities": ["code"],
        }),
    )
    .unwrap();
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "long job",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let old_lease = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let old_token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    // Shorten the lease so the maintenance sweeper can expire it.
    c.request(
        "lease.renew",
        json!({ "leaseId": old_lease, "fencingToken": old_token, "ttlMs": 20 }),
    )
    .unwrap();
    assert!(
        wait_until(
            || {
                let d = c.request("task.get", json!({ "taskId": task_id })).unwrap();
                d["task"]["attempt"].as_i64().unwrap_or(0) >= 2
                    && d["leases"].as_array().unwrap().iter().any(|l| l["status"] == "expired")
            },
            Duration::from_secs(3)
        ),
        "expired lease was not swept and retried"
    );
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(detail["task"]["status"], "assigned");
    assert_eq!(detail["task"]["attempt"], 2);
    let active = detail["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["status"] == "active")
        .unwrap();
    assert_ne!(active["leaseId"], old_lease.as_str());
    assert!(active["fencingToken"].as_i64().unwrap() > old_token);
    // Old holder cannot write with the expired lease/token.
    let err = c
        .request(
            "task.progress",
            json!({
                "leaseId": old_lease,
                "fencingToken": old_token,
                "stage": "progress",
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);
    let audit = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "limit": 500 }),
        )
        .unwrap();
    let kinds: Vec<String> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    assert!(kinds.contains(&"lease.expired".to_string()), "{kinds:?}");
    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
