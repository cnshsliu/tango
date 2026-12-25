mod common;
use common::{wait_until, TestRoot};
use serde_json::json;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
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
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn managed_worker_environment_is_sanitized_and_secret_free() {
    let t = TestRoot::new("worker-env");
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("base.txt"), "base\n").unwrap();
    git(&repo, &["add", "base.txt"]);
    git(&repo, &["commit", "-m", "initial"]);

    std::env::set_var("TKNET_API_KEY", "super-secret-should-not-leak");
    std::env::set_var("TANGO_TEST_SECRET", "another-secret-value");
    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "secret isolation",
                "autonomy": "autonomous",
                "budgetCny": 10,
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
                "name": "env-check",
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
                "title": "probe env",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request("worktree.create", json!({ "taskId": task_id }))
        .unwrap();
    let command = "printf '%s|%s' \"${TKNET_API_KEY:-missing}\" \"${TANGO_TEST_SECRET:-missing}\" > probe.txt && git add probe.txt && git -c user.name=w -c user.email=w@local commit -m probe";
    c.request(
        "worker.spawn",
        json!({
            "swarmId": swarm_id,
            "memberId": member_id,
            "program": bin(),
            "args": [
                "worker", "loop",
                "--root", root_path.display().to_string(),
                "--swarm", swarm_id,
                "--member", member_id,
                "--command", command,
            ],
            "cwd": t.path.display().to_string(),
        }),
    )
    .unwrap();
    assert!(
        wait_until(
            || {
                c.request("task.get", json!({ "taskId": task_id }))
                    .map(|d| d["task"]["status"] == "completed")
                    .unwrap_or(false)
            },
            Duration::from_secs(10)
        ),
        "worker did not complete env probe task"
    );
    let branch = c
        .request("task.get", json!({ "taskId": task_id }))
        .unwrap()["task"]["branch"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        git(&repo, &["show", &format!("{branch}:probe.txt")]),
        "missing|missing",
        "host secrets leaked into managed worker environment"
    );
    let _ = c.request("worker.stop", json!({ "memberId": member_id, "graceMs": 500 }));
    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
    std::env::remove_var("TKNET_API_KEY");
    std::env::remove_var("TANGO_TEST_SECRET");
}
