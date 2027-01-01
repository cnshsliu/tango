mod common;
use common::{wait_until, TestRoot};
use serde_json::{json, Value};
use std::process::{Command, Output};
use std::time::Duration;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::store::Store;
use tango_swarm::supervisor::ProcessSpec;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tango-swarm-runtime")
}
fn run(home: &std::path::Path, root: &SwarmRoot, args: &[&str]) -> Output {
    Command::new(bin())
        .args(args)
        .arg("--root")
        .arg(root.path())
        .env("TANGO_HOME", home)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap()
}
fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[cfg(unix)]
#[path = "cli/attention_pty.rs"]
mod attention_pty;

#[test]
fn launch_requires_proxy_before_worker_spawn() {
    let t = TestRoot::new("launch-preflight");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let root = SwarmRoot::at(&t.path);
    let out = run(&home, &root, &["swarm", "launch", "sw-test"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("modelProxy"), "{}", text(&out));
    let out = run(&home, &root, &["swarm", "create", "--goal", "code", "--launch"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("modelProxy"), "{}", text(&out));
}

#[test]
fn daemon_loads_only_the_selected_route_from_its_own_config() {
    let t = TestRoot::new("live-route");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let root = SwarmRoot::at(t.path.join("runtime"));
    let run = |args: &[&str]| run(&home, &root, args);
    let out = run(&["connect"]);
    assert!(out.status.success(), "{}", text(&out));
    let client = tango_swarm::client::Client::connect_local(&root).unwrap();
    let route = |id: &str, reload: bool| client.request("model.route", json!({
        "swarmId":id, "reload":reload, "model":"not-trusted"
    }));
    let proxy = json!({"model":"own","url":"https://example.org/v1/chat/completions","secretName":"ref-a"});
    let task_proxy = json!({"model":"task-model","url":"https://example.org/v1/chat/completions","secretName":"ref-a","inputPriceCnyPerMillionTokens":2,"outputPriceCnyPerMillionTokens":10});
    std::fs::write(home.join("config.json"), json!({"swarm":{"modelProxy":{
        "routes":{"sw-a":proxy,"sw-b":proxy},"taskRoutes":{"t-a":task_proxy}
    }}}).to_string()).unwrap();
    assert!(route("sw-a", false).is_err());
    let a = route("sw-a", true).unwrap();
    assert_eq!(a["model"], "own");
    assert_eq!(a["explicit"], true);
    assert_eq!(a["routeScope"], "swarm");
    let task_route = client.request("model.route", json!({
        "swarmId":"sw-a","taskId":"t-a","reload":true,"model":"ignored"
    })).unwrap();
    assert_eq!(task_route["model"], "task-model");
    assert_eq!(task_route["routeScope"], "task");
    assert_eq!(task_route["explicit"], true);
    assert!(route("sw-b", false).is_err());
    assert!(route("sw-unknown", true).is_err());
    let mut changed = proxy.clone();
    changed["inputPriceCnyPerMillionTokens"] = json!(8);
    changed["url"] = json!("https://example.org/other");
    std::fs::write(home.join("config.json"), json!({"swarm":{"modelProxy":{
        "routes":{"sw-a":changed}
    }}}).to_string()).unwrap();
    assert!(route("sw-a", true).is_err(), "must not reset a running admission window");
    std::fs::write(home.join("config.json"), "{}").unwrap();
    assert!(route("sw-a", true).is_err());
    assert_eq!(route("sw-a", false).unwrap(), a);
    drop(client);
    assert!(run(&["stop"]).status.success());
}

#[test]
fn cli_connect_status_doctor_backup_stop_workflow() {
    let t = TestRoot::new("cli-flow");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let root = SwarmRoot::at(&t.path);
    let out = run(&home, &root, &["connect"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let out = run(&home, &root, &["status", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let status: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["state"], "running");
    assert_eq!(status["protocolVersion"], 1);

    let out = run(&home, &root, &["doctor", "--json"]);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    assert!(out.status.code() == Some(0), "doctor failed: {} {}", text(&out), doc);

    let out = run(&home, &root, &["backup", "create"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let created: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = created["backupId"].as_str().unwrap().to_string();
    let out = run(&home, &root, &["backup", "list", "--json"]);
    let listed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(listed["backups"][0]["id"], id);
    let out = run(&home, &root, &["backup", "verify", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let out = run(&home, &root, &["backup", "verify", "missing-id"]);
    assert_eq!(out.status.code(), Some(4), "{}", text(&out));

    let out = run(&home, &root, &["stop"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(!root.runtime_meta().exists());
    let out = run(&home, &root, &["status"]);
    assert_eq!(out.status.code(), Some(3), "expected unavailable: {}", text(&out));
    let out = run(&home, &root, &["stop"]); // idempotent
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
}

#[test]
fn cli_restore_upgrade_prepare_and_rollback_exit_codes() {
    let t = TestRoot::new("cli-upgrade");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let root = SwarmRoot::at(&t.path);
    assert_eq!(run(&home, &root, &["connect"]).status.code(), Some(0));
    let out = run(&home, &root, &["backup", "create"]);
    let bid = serde_json::from_slice::<Value>(&out.stdout).unwrap()["backupId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(run(&home, &root, &["stop"]).status.code(), Some(0));

    let out = run(&home, &root, &["restore", "--backup", &bid]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], true);
    let shadow_id = report["shadowId"].as_str().unwrap().to_string();
    let out = run(&home, &root, &["restore", "--shadow", &shadow_id, "--activate"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));

    assert_eq!(run(&home, &root, &["connect"]).status.code(), Some(0));
    let out = run(&home, &root, &["upgrade", "prepare", "--to-version", "0.4.0"]);
    assert_eq!(out.status.code(), Some(75), "{}", text(&out));
    assert!(wait_until(
        || !root.runtime_meta().exists(),
        Duration::from_secs(5)
    ));
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(root.upgrade_state()).unwrap()).unwrap();
    assert_eq!(state["phase"], "prepared");
    let out = run(&home, &root, &["upgrade", "status", "--json"]);
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["phase"],
        "prepared"
    );
    let out = run(&home, &root, &["upgrade", "rollback"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let out = run(&home, &root, &["upgrade", "status", "--json"]);
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["phase"],
        "rolledBack"
    );

    let out = Command::new(bin()).arg("bogus").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn runtime_wires_supervisor_events_idle_and_drain_tree_kill() {
    let t = TestRoot::new("runtime-sup");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    {
        let mut s = Store::open(&root.db_path(), 3).unwrap();
        s.migrate().unwrap();
        s.connection()
            .execute(
                "INSERT INTO supervised_processes(id,owner_kind,owner_id,pid,spec_json,state,started_at_ms) \
                 VALUES('old', 'test','o', 424242, '{}', 'running', 1)",
                [],
            )
            .unwrap();
    }
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub = c.subscribe(Some(0), None).unwrap();
    match sub.next(Duration::from_secs(2)).unwrap() {
        tango_swarm::client::StreamItem::Event(e) => {
            assert_eq!(e.kind, "process.recovered_orphaned")
        }
        other => panic!("unexpected {other:?}"),
    }
    drop(sub);
    let sup = srv.supervisor();
    assert_eq!(sup.active_count(), 0);
    std::fs::create_dir_all(t.path.join("logs")).unwrap();
    // Child script records its own PID and sleeps; we verify shutdown kills it.
    let pids = t.path.join("child-pid.txt");
    #[cfg(unix)]
    let (program, args) = (
        "/bin/sh",
        vec![
            "-c".to_string(),
            format!("echo $$ > '{}'; sleep 30", pids.display()),
        ],
    );
    #[cfg(windows)]
    let (program, args) = (
        "powershell",
        vec![
            "-NoProfile".to_string(),
            "-Command".to_string(),
            format!("$PID | Out-File '{}'; Start-Sleep 30", pids.display()),
        ],
    );
    let spawned = sup
        .spawn(
            "test",
            "owner",
            ProcessSpec {
                program: program.into(),
                args,
                cwd: t.path.clone(),
                env: vec![],
                log_dir: t.path.join("logs"),
            },
        )
        .unwrap();
    assert!(wait_until(|| pids.exists(), Duration::from_secs(5)));
    assert_eq!(
        c.request("runtime.status", serde_json::json!({})).unwrap()["activeProcesses"],
        1
    );
    c.request("runtime.shutdown", serde_json::json!({"graceMs": 500}))
        .unwrap();
    let outcome = srv.wait().unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert!(sup
        .wait(&spawned.id, Duration::from_secs(2))
        .unwrap()
        .is_some());
    assert_eq!(
        sup.list()
            .iter()
            .find(|r| r.id == spawned.id)
            .unwrap()
            .state,
        tango_swarm::supervisor::ProcessState::Stopped
    );
}

#[test]
fn cli_swarm_control_workflow() {
    let t = TestRoot::new("cli-swarm");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let root = SwarmRoot::at(&t.path);
    let out = run(&home, &root, &["swarm", "create", "--goal", "cli goal", "--budget", "10"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let created: Value = serde_json::from_slice(&out.stdout).unwrap();
    let swarm_id = created["swarmId"].as_str().unwrap().to_string();
    let out = run(&home, &root, &["swarm", "list", "--json"]);
    let listed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(listed["swarms"][0]["swarmId"], swarm_id);
    let out = run(&home, &root, &["swarm", "status", &swarm_id, "--json"]);
    let status: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["swarm"]["state"], "running");
    let out = run(&home, &root, &["swarm", "pause", &swarm_id,"--by","operator","--reason","maintenance"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let detail = || c.request("swarm.get", json!({"swarmId":swarm_id})).unwrap()["swarm"]["pauseDetail"].clone();
    assert_eq!(detail()["reason"],"maintenance");
    c.request("swarm.resume",json!({"swarmId":swarm_id})).unwrap();
    assert!(detail().is_null());
    let out = Command::new(bin()).args(["swarm","pause",&swarm_id,"--root"]).arg(root.path())
        .env("TANGO_HOME",&home).env("TANGO_SCHEDULED_TASK_NAME","budget-check")
        .env("TANGO_SCHEDULED_SESSION_ID","run-123").output().unwrap();
    assert!(out.status.success(),"{}",text(&out));
    let d = detail();
    assert_eq!(d["requestedBy"],"task:budget-check");
    assert_eq!(d["source"],"scheduled-task");
    assert_eq!(d["sessionId"],"run-123");
    assert_eq!(d["transport"],"ipc");
    let out = run(&home, &root, &["swarm", "resume", &swarm_id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let out = run(&home, &root, &["swarm", "tasks", &swarm_id, "--json"]);
    let tasks: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(tasks["tasks"].as_array().unwrap().len(), 0);
    let out = run(&home, &root, &["stop"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
}

#[test]
fn cli_approvals_events_and_tui_snapshot_expose_control_surface() {
    let t = TestRoot::new("cli-tui");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let root = SwarmRoot::at(&t.path);
    let out = run(
        &home,
        &root,
        &["swarm", "create", "--goal", "tui observed goal", "--autonomy", "guarded", "--budget", "10"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let swarm_id = serde_json::from_slice::<Value>(&out.stdout).unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    c.request(
        "member.add",
        serde_json::json!({
            "swarmId": swarm_id,
            "role": "implementer",
            "name": "cli-worker",
            "capabilities": ["code"],
        }),
    )
    .unwrap();
    c.request(
        "task.create",
        serde_json::json!({
            "swarmId": swarm_id,
            "title": "tui observed task",
            "description": "visible in TUI",
            "risk": "low",
        }),
    )
    .unwrap();
    let action = c
        .request(
            "action.begin",
            serde_json::json!({
                "swarmId": swarm_id,
                "actor": "cli-worker",
                "actionKind": "deploy.production",
                "risk": "high_risk",
                "idempotencyKey": "cli-tui-approval",
            }),
        )
        .unwrap();
    let approval_id = action["approvalId"].as_str().unwrap().to_string();

    let out = run(&home, &root, &["swarm", "approvals", &swarm_id, "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let approvals: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(approvals["approvals"][0]["approvalId"], approval_id);
    assert_eq!(approvals["approvals"][0]["status"], "pending");

    let out = run(&home, &root, &["tui", "--once"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let snapshot = String::from_utf8_lossy(&out.stdout);
    assert!(snapshot.contains("Tango Swarm TUI snapshot"), "{snapshot}");
    assert!(snapshot.contains("tui observed goal"), "{snapshot}");
    assert!(snapshot.contains("tui observed task"), "{snapshot}");
    assert!(snapshot.contains("action:high_risk"), "{snapshot}");
    assert!(snapshot.contains(&approval_id), "{snapshot}");

    // Non-TTY invocation without --once degrades to the same snapshot instead of hanging.
    let out = run(&home, &root, &["tui"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(String::from_utf8_lossy(&out.stdout).contains("Tango Swarm TUI snapshot"));

    let out = run(
        &home,
        &root,
        &["swarm", "approve", &approval_id, "--by", "cli-reviewer", "--reason", "checked"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let decided: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(decided["status"], "approved");

    let out = run(&home, &root, &["swarm", "events", &swarm_id, "--after", "0", "--limit", "100", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let events: Value = serde_json::from_slice(&out.stdout).unwrap();
    let kinds: Vec<String> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    assert!(kinds.contains(&"action.intended".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"approval.decided".to_string()), "{kinds:?}");

    let out = run(&home, &root, &["stop"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
}

#[test]
fn cli_swarm_plan_accepts_file_and_stdin_json() {
    let t = TestRoot::new("cli-plan");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let root = SwarmRoot::at(&t.path);
    let out = run(&home, &root, &["swarm", "create", "--goal", "cli planned goal"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let swarm_id = serde_json::from_slice::<Value>(&out.stdout).unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let plan_file = t.path.join("plan.json");
    std::fs::write(
        &plan_file,
        r#"{"tasks":[{"ref":"one","title":"first"},{"ref":"two","title":"second","dependsOn":["one"]}]}"#,
    )
    .unwrap();
    let out = run(
        &home,
        &root,
        &["swarm", "plan", &swarm_id, "--file", plan_file.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let planned: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(planned["mode"], "explicit");
    assert_eq!(planned["tasks"].as_array().unwrap().len(), 2);
    let first = planned["tasks"][0]["taskId"].as_str().unwrap();
    assert_eq!(planned["tasks"][1]["dependsOn"][0], first);

    // Stdin JSON array works for piping model/CLI output into the planner.
    let mut child = Command::new(bin())
        .args(["swarm", "plan", &swarm_id, "--file", "-", "--root"])
        .arg(root.path())
        .env("TANGO_HOME", &home)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"[{"ref":"pipe","title":"from stdin"}]"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let planned: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(planned["tasks"][0]["title"], "from stdin");

    let out = run(&home, &root, &["stop"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
}

#[test]
fn generic_rpc_cli_covers_new_protocol_surfaces_and_stdin_params() {
    let t = TestRoot::new("cli-rpc");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let root = SwarmRoot::at(&t.path);
    let out = run(&home, &root, &["rpc", "template.list"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let templates: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(templates["templates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tpl| tpl["id"] == "software-delivery"));

    // Complex parameters come from a JSON file or stdin.
    let mut child = Command::new(bin())
        .args(["rpc", "swarm.create", "--file", "-", "--root"])
        .arg(root.path())
        .env("TANGO_HOME", &home)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{"goal":"rpc created swarm","templateId":"software-delivery"}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let created: Value = serde_json::from_slice(&out.stdout).unwrap();
    let swarm_id = created["swarmId"].as_str().unwrap().to_string();
    assert_eq!(created["template"]["id"], "software-delivery");
    let detail = c_rpc(&home, &root, "swarm.get", &json!({ "swarmId": swarm_id }));
    assert_eq!(detail["swarm"]["goal"], "rpc created swarm");
    let member_id = detail["members"][0]["memberId"].as_str().unwrap().to_string();
    let grants = c_rpc(
        &home,
        &root,
        "member.grants",
        &json!({ "memberId": member_id }),
    );
    assert!(grants["capabilities"].as_array().unwrap().contains(&json!("code")));

    // Non-object params and failing protocol calls exit with an error.
    let bad = Command::new(bin())
        .args(["rpc", "swarm.list", "--file", "-", "--root"])
        .arg(root.path())
        .env("TANGO_HOME", &home)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut bad = bad;
    bad.stdin.as_mut().unwrap().write_all(b"[1,2]").unwrap();
    let out = bad.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let unknown = run(&home, &root, &["rpc", "does.not.exist"]);
    assert_eq!(unknown.status.code(), Some(1));
    let usage = run(&home, &root, &["rpc"]);
    assert_eq!(usage.status.code(), Some(2));

    let out = run(&home, &root, &["stop"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
}

fn c_rpc(home: &std::path::Path, root: &SwarmRoot, method: &str, params: &Value) -> Value {
    let params_file = root.path().join(format!("rpc-{method}.json"));
    std::fs::write(&params_file, params.to_string()).unwrap();
    let out = run(
        home,
        root,
        &["rpc", method, "--file", params_file.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    serde_json::from_slice(&out.stdout).unwrap()
}
