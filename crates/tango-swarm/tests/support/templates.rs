mod common;
use common::TestRoot;
use serde_json::{json, Value};
use std::process::Command;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tango-swarm-runtime")
}

#[test]
fn software_template_catalog_selects_roles_plan_and_respects_overrides() {
    let t = TestRoot::new("templates");
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();

    let listed = c.request("template.list", json!({})).unwrap();
    let templates = listed["templates"].as_array().unwrap();
    let software = templates
        .iter()
        .find(|tpl| tpl["id"] == "software-delivery")
        .expect("software-delivery template");
    assert_eq!(software["version"], 1);
    assert_eq!(software["source"], "builtin");
    assert_eq!(software["autoPlan"], true);
    assert_eq!(software["maxConcurrency"], 3);
    assert_eq!(software["roles"].as_array().unwrap().len(), 3);

    let shown = c
        .request("template.get", json!({ "templateId": "software-delivery" }))
        .unwrap();
    assert_eq!(shown["template"]["topology"], "adaptiveHybrid");
    let missing = c
        .request("template.get", json!({ "templateId": "missing-template" }))
        .unwrap_err();
    assert_eq!(missing.code, tango_swarm::protocol::ErrorCode::NotFound);

    // Automatic selection picks the software template and applies its team + DAG defaults.
    let created = c
        .request(
            "swarm.create",
            json!({
                "goal": "实现用户登录功能并补充测试",
                "autonomy": "guarded",
                "templateId": "auto",
                "acceptance": [{"text": "login works"}],
            }),
        )
        .unwrap();
    let swarm_id = created["swarmId"].as_str().unwrap().to_string();
    assert_eq!(created["template"]["id"], "software-delivery");
    assert_eq!(created["template"]["version"], 1);
    assert_eq!(created["template"]["members"].as_array().unwrap().len(), 3);
    assert_eq!(created["tasks"].as_array().unwrap().len(), 2);

    let detail = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
    let swarm = &detail["swarm"];
    assert_eq!(swarm["templateId"], "software-delivery");
    assert_eq!(swarm["templateVersion"], 1);
    assert_eq!(swarm["budgetCny"], 50.0);
    assert_eq!(swarm["maxConcurrency"], 3);
    assert_eq!(swarm["maxAttempts"], 3);
    assert_eq!(swarm["topology"], "adaptiveHybrid");
    let members = detail["members"].as_array().unwrap();
    assert_eq!(members.len(), 3);
    let implementer = members
        .iter()
        .find(|m| m["role"] == "implementer")
        .unwrap();
    assert_eq!(implementer["capabilities"], json!(["code"]));
    assert_eq!(implementer["status"], "busy");
    assert!(members.iter().any(|m| m["role"] == "tester"));
    assert!(members.iter().any(|m| m["role"] == "reviewer"));

    let tasks = c.request("task.list", json!({ "swarmId": swarm_id })).unwrap();
    let task_rows = tasks["tasks"].as_array().unwrap();
    let implement_task = task_rows
        .iter()
        .find(|task| task["title"].as_str().unwrap().starts_with("Implement:"))
        .unwrap();
    let verify_task = task_rows
        .iter()
        .find(|task| task["title"].as_str().unwrap().starts_with("Verify:"))
        .unwrap();
    assert_eq!(implement_task["status"], "assigned");
    assert_eq!(verify_task["status"], "pending");

    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 200 }))
        .unwrap();
    let kinds: Vec<String> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    for expected in ["template.applied", "member.added", "swarm.planned", "task.created"] {
        assert!(kinds.contains(&expected.to_string()), "{kinds:?}");
    }

    // Explicit settings win over template defaults; autoTeam/autoPlan can be disabled.
    let custom = c
        .request(
            "swarm.create",
            json!({
                "goal": "small refactor",
                "templateId": "software-delivery",
                "budgetCny": 7,
                "maxConcurrency": 1,
                "maxAttempts": 2,
                "topology": "hierarchical",
                "autoPlan": false,
                "autoTeam": false,
            }),
        )
        .unwrap();
    let custom_id = custom["swarmId"].as_str().unwrap().to_string();
    assert_eq!(custom["template"]["members"].as_array().unwrap().len(), 0);
    assert_eq!(custom["tasks"].as_array().unwrap().len(), 0);
    let custom_detail = c.request("swarm.get", json!({ "swarmId": custom_id })).unwrap();
    assert_eq!(custom_detail["swarm"]["budgetCny"], 7.0);
    assert_eq!(custom_detail["swarm"]["maxConcurrency"], 1);
    assert_eq!(custom_detail["swarm"]["maxAttempts"], 2);
    assert_eq!(custom_detail["swarm"]["topology"], "hierarchical");
    assert_eq!(custom_detail["swarm"]["templateVersion"], 1);
    assert_eq!(custom_detail["members"].as_array().unwrap().len(), 0);

    // Version mismatch and unmatched automatic selection fail clearly.
    let wrong_version = c
        .request(
            "swarm.create",
            json!({
                "goal": "feature",
                "templateId": "software-delivery",
                "templateVersion": 99,
            }),
        )
        .unwrap_err();
    assert_eq!(wrong_version.code, tango_swarm::protocol::ErrorCode::Conflict);
    let unmatched = c
        .request(
            "swarm.create",
            json!({ "goal": "write a haiku about autumn", "templateId": "auto" }),
        )
        .unwrap_err();
    assert_eq!(unmatched.code, tango_swarm::protocol::ErrorCode::InvalidRequest);

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();

    // CLI catalog inspection and template-based creation.
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let cli_root = SwarmRoot::at(t.path.join("cli-runtime"));
    let run_cli = |args: &[&str]| -> std::process::Output {
        Command::new(bin())
            .args(args)
            .arg("--root")
            .arg(cli_root.path())
            .env("TANGO_HOME", &home)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    };
    let out = run_cli(&["template", "list", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let list_text = String::from_utf8_lossy(&out.stdout);
    assert!(list_text.contains("software-delivery"), "{list_text}");
    let out = run_cli(&["template", "show", "software-delivery", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let shown: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(shown["template"]["id"], "software-delivery");
    let out = run_cli(&[
        "swarm",
        "create",
        "--goal",
        "build a CLI feature",
        "--template",
        "software-delivery",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let created: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(created["template"]["id"], "software-delivery");
    assert_eq!(created["tasks"].as_array().unwrap().len(), 2);
    let _ = run_cli(&["stop"]);
}
