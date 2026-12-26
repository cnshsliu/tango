mod common;
use common::{wait_until, TestRoot};
use serde_json::json;
use std::time::Duration;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::objects::ObjectStore;
use tango_swarm::paths::SwarmRoot;

#[test]
fn archive_reports_degraded_integrity_when_referenced_objects_are_missing() {
    let t = TestRoot::new("archive-degraded");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let objects = ObjectStore::new(&root);
    let (digest, _) = objects.put_bytes(b"large artifact bytes").unwrap();

    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "object archive",
                "autonomy": "guarded",
                "budgetCny": 10,
                "acceptance": [{"id": "a1", "text": "done"}],
            }),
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
            "name": "m",
            "capabilities": ["code"],
        }),
    )
    .unwrap();
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "produce artifact",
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
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_id,
            "leaseId": lease_id,
            "fencingToken": token,
            "kind": "report",
            "digest": digest,
            "summary": "large report",
            "evidence": {"verified": true},
        }),
    )
    .unwrap();
    c.request(
        "task.complete",
        json!({ "leaseId": lease_id, "fencingToken": token }),
    )
    .unwrap();
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": swarm_id,
            "criterionId": "a1",
            "status": "satisfied",
            "evaluatedBy": "user",
        }),
    )
    .unwrap();
    assert!(wait_until(
        || c.request("archive.get", json!({ "archiveId": swarm_id }))
            .map(|v| v["archive"]["integrity"]["degraded"] == false)
            .unwrap_or(false),
        Duration::from_secs(8)
    ));
    let healthy = c
        .request("archive.get", json!({ "archiveId": swarm_id }))
        .unwrap();
    assert_eq!(healthy["archive"]["integrity"]["degraded"], false);
    assert!(healthy["archive"]["integrity"]["missingObjectDigests"]
        .as_array()
        .unwrap()
        .is_empty());

    // Removing the referenced large object makes the degradation explicit in list/get/export.
    std::fs::remove_file(objects.path_for(&digest)).unwrap();
    let degraded = c
        .request("archive.get", json!({ "archiveId": swarm_id }))
        .unwrap();
    assert_eq!(degraded["archive"]["integrity"]["degraded"], true);
    assert_eq!(
        degraded["archive"]["integrity"]["missingObjectDigests"],
        json!([digest])
    );
    assert!(degraded["archive"]["integrity"]["note"]
        .as_str()
        .unwrap()
        .contains("do not certify current artifacts"));
    let listed = c.request("archive.list", json!({})).unwrap();
    let row = listed["archives"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["archiveId"] == swarm_id.as_str())
        .unwrap();
    assert_eq!(row["integrity"]["degraded"], true);
    let exported = c
        .request("archive.export", json!({ "archiveId": swarm_id }))
        .unwrap();
    assert_eq!(exported["archive"]["integrity"]["degraded"], true);
}
