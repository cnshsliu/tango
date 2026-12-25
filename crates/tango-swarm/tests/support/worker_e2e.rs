mod common;
use common::TestRoot;
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tango-swarm-runtime")
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=test", "-c", "user.email=test@local"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}{}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn worker_process_executes_task_in_worktree_and_integrates() {
    let t = TestRoot::new("worker-e2e");
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("app.txt"), "v0\n").unwrap();
    git(&repo, &["add", "app.txt"]);
    git(&repo, &["commit", "-m", "initial"]);

    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "worker delivers change",
                "autonomy": "autonomous",
                "budgetCny": 30,
                "projectRoot": repo.display().to_string(),
                "baseRef": "main",
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member_id = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "worker-1",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "change app.txt",
                "description": "write v1-worker into app.txt",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let wt = c
        .request("worktree.create", json!({ "taskId": task_id }))
        .unwrap();
    assert!(wt["branch"].as_str().unwrap().starts_with("swarm/"));

    let out = Command::new(bin())
        .args([
            "worker",
            "run",
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            &swarm_id,
            "--member",
            &member_id,
            "--command",
            "test -n \"$TANGO_TASK_TITLE\" && test -n \"$TANGO_TASK_DESCRIPTION\" && printf 'v1-worker\\n' > app.txt",
        ])
        .env("TANGO_HOME", t.config_home())
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0), "{text}");
    let worker_result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(worker_result["taskId"], task_id);
    assert_eq!(worker_result["status"], "completed");

    let finished = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(finished["task"]["status"], "completed");
    assert_eq!(finished["deliverables"].as_array().unwrap().len(), 1);
    assert_eq!(finished["deliverables"][0]["kind"], "command");
    assert!(
        finished["deliverables"][0]["refUri"]
            .as_str()
            .unwrap_or("")
            .starts_with("git:"),
        "worker should auto-commit worktree changes: {}",
        finished["deliverables"][0]
    );

    let processed = c
        .request("integration.process", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(processed["results"][0]["status"], "merged");
    let branch = processed["integrationBranch"].as_str().unwrap();
    assert_eq!(
        git(&repo, &["show", &format!("{branch}:app.txt")]),
        "v1-worker"
    );
    // User's working tree/main branch stay untouched.
    assert_eq!(std::fs::read_to_string(repo.join("app.txt")).unwrap(), "v0\n");
    assert_eq!(git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
