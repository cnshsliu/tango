mod common;
use common::TestRoot;
use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Stdio};
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tango-swarm-runtime")
}

fn run_cli(root: &SwarmRoot, args: &[&str], stdin: Option<&str>) -> (i32, String, String) {
    let mut cmd = Command::new(bin());
    cmd.args(args);
    cmd.arg("--root").arg(root.path().as_os_str());
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    if let Some(input) = stdin {
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

#[test]
fn define_previews_without_creating_and_requires_explicit_confirmations() {
    let t = TestRoot::new("creation-define");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();

    let preview = c
        .request(
            "swarm.define",
            json!({
                "goal": "实现用户登录接口并补充测试",
                "templateId": "auto",
            }),
        )
        .unwrap();
    assert_eq!(preview["requiresConfirmation"], true);
    assert_eq!(
        preview["missingConfirmations"],
        json!(["autonomy", "budgetCny"])
    );
    assert_eq!(preview["definition"]["templateId"], "software-delivery");
    assert_eq!(preview["definition"]["templateVersion"], 1);
    assert_eq!(preview["definition"]["autonomy"], Value::Null);
    assert_eq!(preview["definition"]["budgetCny"], Value::Null);
    assert_eq!(
        preview["definition"]["acceptance"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(preview["planPreview"].as_array().unwrap().len(), 2);
    assert_eq!(preview["template"]["roles"].as_array().unwrap().len(), 3);
    // Preview is read-only.
    assert_eq!(
        c.request("swarm.list", json!({})).unwrap()["swarms"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Generic goals without software hints warn rather than inventing a team.
    let generic = c
        .request(
            "swarm.define",
            json!({ "goal": "organize the quarterly offsite" }),
        )
        .unwrap();
    assert_eq!(generic["template"], Value::Null);
    assert!(generic["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w.as_str().unwrap().contains("no team template")));
    assert!(generic["warnings"].as_array().unwrap().iter().any(|w| w
        .as_str()
        .unwrap()
        .contains("acceptance criteria were inferred")));

    // Supplying choices clears the missing confirmations but still returns a preview.
    let ready = c
        .request(
            "swarm.define",
            json!({
                "goal": "build a tested API",
                "autonomy": "supervised",
                "budgetCny": 22.5,
                "acceptance": [{"text": "API integration test passes"}],
            }),
        )
        .unwrap();
    assert_eq!(ready["missingConfirmations"], json!([]));
    assert_eq!(ready["requiresConfirmation"], true);
    assert_eq!(ready["definition"]["autonomy"], "supervised");
    assert_eq!(ready["definition"]["budgetCny"], 22.5);

    let bad_autonomy = c
        .request("swarm.define", json!({ "goal": "x", "autonomy": "yolo" }))
        .unwrap_err();
    assert_eq!(
        bad_autonomy.code,
        tango_swarm::protocol::ErrorCode::InvalidRequest
    );
}

#[test]
fn declarative_file_creation_matches_runtime_validation_and_strips_permissions() {
    let t = TestRoot::new("creation-file");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();

    let path = t.path.join("swarm.json");
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&json!({
            "goal": "implement a tested CSV exporter",
            "autonomy": "guarded",
            "budgetCny": 18,
            "templateId": "software-delivery",
            "acceptance": [{"id": "a1", "text": "CSV export test passes"}],
            "allowedDirs": ["/tmp/claimed-by-file"],
            "allowedTools": ["shell"]
        }))
        .unwrap(),
    )
    .unwrap();
    let (code, stdout, stderr) = run_cli(
        &root,
        &["swarm", "create", "--file", path.to_str().unwrap()],
        None,
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stderr.contains("ignored declarative permission fields"));
    let created: Value = serde_json::from_str(stdout.trim()).unwrap();
    let swarm_id = created["swarmId"].as_str().unwrap();
    let detail = c
        .request("swarm.get", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(detail["swarm"]["templateId"], "software-delivery");
    assert_eq!(detail["swarm"]["budgetCny"], 18.0);
    for member in detail["members"].as_array().unwrap() {
        assert_eq!(member["allowedDirs"], json!([]));
        assert_eq!(member["allowedTools"], json!([]));
    }
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 100 }))
        .unwrap();
    let created_event = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "swarm.created")
        .unwrap();
    assert_eq!(created_event["payload"]["creationSource"], "file");
    assert_eq!(created_event["payload"]["templateId"], "software-delivery");

    // Missing autonomy/budget/acceptance or unknown fields fail before creation.
    let before = c.request("swarm.list", json!({})).unwrap()["swarms"]
        .as_array()
        .unwrap()
        .len();
    for (name, doc) in [
        (
            "no-autonomy.json",
            json!({"goal": "x", "budgetCny": 5, "acceptance": [{"text": "done"}]}),
        ),
        (
            "no-budget.json",
            json!({"goal": "x", "autonomy": "guarded", "acceptance": [{"text": "done"}]}),
        ),
        (
            "no-acceptance.json",
            json!({"goal": "x", "autonomy": "guarded", "budgetCny": 5}),
        ),
        (
            "unknown-field.json",
            json!({
                "goal": "x",
                "autonomy": "guarded",
                "budgetCny": 5,
                "acceptance": [{"text": "done"}],
                "secrets": {"token": "x"}
            }),
        ),
    ] {
        let p = t.path.join(name);
        std::fs::write(&p, serde_json::to_string(&doc).unwrap()).unwrap();
        let (code, _, stderr) = run_cli(
            &root,
            &["swarm", "create", "--file", p.to_str().unwrap()],
            None,
        );
        assert_eq!(code, 2, "{name} stderr: {stderr}");
    }
    assert_eq!(
        c.request("swarm.list", json!({})).unwrap()["swarms"]
            .as_array()
            .unwrap()
            .len(),
        before
    );

    // `swarm define --file` previews the same definition without creating.
    let preview_path = t.path.join("preview.json");
    std::fs::write(
        &preview_path,
        serde_json::to_string(&json!({
            "goal": "fix a login bug",
            "templateId": "auto",
            "acceptance": [{"text": "login regression test passes"}]
        }))
        .unwrap(),
    )
    .unwrap();
    let (code, stdout, _) = run_cli(
        &root,
        &["swarm", "define", "--file", preview_path.to_str().unwrap()],
        None,
    );
    assert_eq!(code, 0);
    let preview: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(preview["requiresConfirmation"], true);
    assert_eq!(
        preview["missingConfirmations"],
        json!(["autonomy", "budgetCny"])
    );
    assert_eq!(
        c.request("swarm.list", json!({})).unwrap()["swarms"]
            .as_array()
            .unwrap()
            .len(),
        before
    );
}

#[test]
fn interactive_wizard_creates_same_definition_shape() {
    let t = TestRoot::new("creation-wizard");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();

    // Empty autonomy is rejected; valid choice + budget on stdin creates exactly once.
    let (code, stdout, stderr) = run_cli(
        &root,
        &[
            "swarm",
            "wizard",
            "--goal",
            "实现用户登录功能并补充测试",
            "--template",
            "auto",
        ],
        Some("\nguarded\n25\n"),
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stderr.contains("Recommended configuration:"));
    assert!(stderr.contains("Software delivery team"));
    assert!(stderr.contains("planned tasks:"));
    // `Please choose` proves the empty autonomy answer was rejected rather than defaulted.
    assert!(stderr.contains("Please choose guarded"));
    let created: Value = serde_json::from_str(stdout.trim()).unwrap();
    let swarm_id = created["swarmId"].as_str().unwrap();
    let detail = c
        .request("swarm.get", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(detail["swarm"]["autonomy"], "guarded");
    assert_eq!(detail["swarm"]["budgetCny"], 25.0);
    assert_eq!(detail["swarm"]["templateId"], "software-delivery");
    assert_eq!(detail["swarm"]["templateVersion"], 1);
    assert_eq!(detail["members"].as_array().unwrap().len(), 3);
    assert_eq!(detail["acceptanceStates"].as_array().unwrap().len(), 1);
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 100 }))
        .unwrap();
    let event = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "swarm.created")
        .unwrap();
    assert_eq!(event["payload"]["creationSource"], "wizard");

    // Interactive wizard accepts the suggested budget on Enter.
    let (code, stdout, stderr) = run_cli(
        &root,
        &[
            "swarm",
            "wizard",
            "--goal",
            "implement a small CLI tool",
            "--template",
            "auto",
        ],
        Some("autonomous\n\n"),
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let created: Value = serde_json::from_str(stdout.trim()).unwrap();
    let detail = c
        .request(
            "swarm.get",
            json!({ "swarmId": created["swarmId"].as_str().unwrap() }),
        )
        .unwrap();
    assert_eq!(detail["swarm"]["autonomy"], "autonomous");
    assert_eq!(detail["swarm"]["budgetCny"], 50.0);
}
