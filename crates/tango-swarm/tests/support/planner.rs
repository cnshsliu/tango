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
fn create_with_auto_plan_builds_dependency_aware_software_dag() {
    let (_t, srv, c) = start("plan-auto");
    let created = c
        .request(
            "swarm.create",
            json!({
                "goal": "add feature X",
                "autonomy": "guarded",
                "budgetCny": 20,
                "autoPlan": true,
                "acceptance": [{"text": "feature X works"}],
            }),
        )
        .unwrap();
    let swarm_id = created["swarmId"].as_str().unwrap().to_string();
    let planned = created["tasks"].as_array().unwrap();
    assert_eq!(planned.len(), 2);
    let implement_id = planned[0]["taskId"].as_str().unwrap().to_string();
    let verify_id = planned[1]["taskId"].as_str().unwrap().to_string();
    assert!(planned[0]["title"].as_str().unwrap().contains("Implement"));
    assert!(planned[1]["title"].as_str().unwrap().contains("Verify"));
    assert_eq!(planned[1]["dependsOn"][0], implement_id);

    // Root task is ready even without members; dependent verification stays pending.
    let tasks = c
        .request("task.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let task_row = |id: &str| {
        tasks["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["taskId"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(task_row(&implement_id)["status"], "ready");
    assert_eq!(task_row(&verify_id)["status"], "pending");

    // Adding an idle code-capable member dispatches the implementation task.
    let _implementer = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "impl",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let tasks = c
        .request("task.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let row = tasks["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["taskId"] == implement_id.as_str())
        .unwrap();
    assert_eq!(row["status"], "assigned");

    // Explicit plan via swarm.plan with parallel roots and a shared dependency.
    let swarm2 = c
        .request("swarm.create", json!({ "goal": "parallel feature" }))
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let plan = c
        .request(
            "swarm.plan",
            json!({
                "swarmId": swarm2,
                "tasks": [
                    {"ref": "api", "title": "build API", "requiredCapabilities": ["code"]},
                    {"ref": "ui", "title": "build UI", "requiredCapabilities": ["code"]},
                    {
                        "ref": "tests",
                        "title": "test both",
                        "risk": "low",
                        "requiredCapabilities": ["test"],
                        "dependsOn": ["api", "ui"],
                    }
                ],
            }),
        )
        .unwrap();
    let planned = plan["tasks"].as_array().unwrap();
    assert_eq!(planned.len(), 3);
    let api_id = planned[0]["taskId"].as_str().unwrap().to_string();
    let ui_id = planned[1]["taskId"].as_str().unwrap().to_string();
    let tests_id = planned[2]["taskId"].as_str().unwrap().to_string();
    assert_eq!(planned[2]["dependsOn"], json!([api_id, ui_id]));
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm2, "limit": 100 }))
        .unwrap();
    assert!(audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "swarm.planned"));

    // Invalid plans are rejected atomically (no partial tasks created).
    let error = c
        .request(
            "swarm.plan",
            json!({
                "swarmId": swarm2,
                "tasks": [
                    {"ref": "a", "title": "first"},
                    {"ref": "b", "title": "second", "dependsOn": ["missing"]}
                ],
            }),
        )
        .unwrap_err();
    assert_eq!(error.code, tango_swarm::protocol::ErrorCode::NotFound);
    let after = c
        .request("task.list", json!({ "swarmId": swarm2 }))
        .unwrap();
    assert_eq!(after["tasks"].as_array().unwrap().len(), 3);
    let duplicate = c
        .request(
            "swarm.plan",
            json!({
                "swarmId": swarm2,
                "tasks": [{"ref": "x", "title": "a"}, {"ref": "x", "title": "b"}],
            }),
        )
        .unwrap_err();
    assert_eq!(duplicate.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    let _ = tests_id;

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
