mod common;
use common::{wait_until, TestRoot};
use serde_json::{json, Value};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;
use tango_swarm::backup::list_backups;
use tango_swarm::client::{Client, StreamItem};
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::store::Store;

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
fn crash_recovery_and_restore_drill_preserves_delivery_and_backups() {
    let t = TestRoot::new("phase1-drill");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"swarm":{"dashboardPort":0,"idleExitSeconds":0,"shutdownGraceMs":1000}}"#,
    )
    .unwrap();
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("service.txt"), "version=1\n").unwrap();
    git(&repo, &["add", "service.txt"]);
    git(&repo, &["commit", "-m", "initial"]);

    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let mut child = Command::new(bin())
        .args(["serve", "--root", root_path.to_str().unwrap()])
        .env("TANGO_HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert!(
        wait_until(
            || Client::connect_local(&root).is_ok(),
            Duration::from_secs(10)
        ),
        "runtime did not become ready"
    );
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "deliver and survive crash",
                "autonomy": "autonomous",
                "budgetCny": 50,
                "acceptance": [
                    { "id": "c1", "text": "change is integrated on swarm branch", "required": true }
                ],
                "projectRoot": repo.display().to_string(),
                "baseRef": "main",
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let worker_member = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "worker",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    // Keep an independent active swarm for the orphan drill. Completed delivery
    // swarms must never be reopened just to start another worker.
    let observer_swarm = c
        .request(
            "swarm.create",
            json!({
                "goal":"crash recovery observer", "autonomy":"guarded", "budgetCny": 1,
                "autoTeam":false
            }),
        )
        .unwrap()["swarmId"]
        .clone();
    let idle_member = c
        .request(
            "member.add",
            json!({
                "swarmId": observer_swarm,
                "role": "observer",
                "name": "idle",
                "capabilities": [],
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
                "title": "deliver version 2",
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
    let command = if cfg!(windows) {
        // MSYS2 git cannot initialize inside the Windows AppContainer
        // (STATUS_DLL_INIT_FAILED); the worker driver snapshots and commits the
        // changed file itself after the command succeeds.
        "echo version=2 > service.txt"
    } else {
        "printf 'version=2\\n' > service.txt && git add service.txt && git -c user.name=w -c user.email=w@local commit -m v2"
    };
    c.request(
        "worker.spawn",
        json!({
            "swarmId": swarm_id,
            "memberId": worker_member,
            "program": bin(),
            "args": [
                "worker", "loop",
                "--root", root_path.display().to_string(),
                "--swarm", swarm_id,
                "--member", worker_member,
                "--command", command,
            ],
            "cwd": t.path.display().to_string(),
        }),
    )
    .unwrap();
    let completed = wait_until(
        || {
            c.request("task.get", json!({ "taskId": task_id }))
                .map(|d| d["task"]["status"] == "completed")
                .unwrap_or(false)
        },
        Duration::from_secs(10),
    );
    if !completed {
        let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
        let workers = c.request("worker.list", json!({ "swarmId": swarm_id })).unwrap();
        panic!("worker did not complete delivery task: task={detail} workers={workers}");
    }
    let branch = format!("swarm/{swarm_id}/integration");
    assert!(
        wait_until(
            || {
                c.request("integration.list", json!({ "swarmId": swarm_id }))
                    .map(|v| {
                        v["queue"]
                            .as_array()
                            .map(|q| q.iter().any(|row| row["status"] == "merged"))
                            .unwrap_or(false)
                    })
                    .unwrap_or(false)
            },
            Duration::from_secs(10)
        ),
        "delivery branch was not auto-integrated"
    );
    let _ = c
        .request("integration.process", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(
        git(&repo, &["show", &format!("{branch}:service.txt")]).trim(),
        "version=2"
    );
    c.request(
        "acceptance.evaluate",
        json!({ "swarmId": swarm_id, "criterionId": "c1", "status": "satisfied", "evaluatedBy": "user" }),
    )
    .unwrap();
    let backup = c
        .request("backup.create", json!({ "kind": "manual" }))
        .unwrap()["backupId"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        tango_swarm::backup::verify_backup(&root, &backup)
            .unwrap()
            .ok
    );

    // Leave only the designated orphan running. The delivery loop otherwise retries
    // its IPC connection forever after the test removes its temporary Runtime root.
    let stopped = c
        .request(
            "worker.stop",
            json!({"memberId":worker_member,"graceMs":500}),
        )
        .unwrap();
    assert_eq!(stopped["stopped"], true);
    // Spawn a second long-lived supervised worker (no task for it) to create an orphan on crash.
    let sleeper = c
        .request(
            "worker.spawn",
            json!({
                "swarmId": observer_swarm,
                "memberId": idle_member,
                "program": bin(),
                "args": [
                    "worker", "loop",
                    "--root", root_path.display().to_string(),
                    "--swarm", observer_swarm,
                    "--member", idle_member,
                    "--command",
                    if cfg!(windows) {
                        "ping -n 60 127.0.0.1 >nul"
                    } else {
                        "sleep 60"
                    },
                ],
                "cwd": t.path.display().to_string(),
            }),
        )
        .unwrap();
    let sleeper_pid = sleeper["pid"].as_u64().unwrap() as i32;
    // Verify delivery branch exists before crash.
    let out = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["rev-parse", "--verify", &format!("refs/heads/{branch}")])
        .output()
        .unwrap();
    assert!(out.status.success());

    // Hard-kill the runtime: lock is released by the OS, stale runtime.json remains.
    child.kill().unwrap();
    let _ = child.wait();
    #[cfg(unix)]
    unsafe {
        libc::kill(-sleeper_pid, libc::SIGKILL);
        libc::kill(sleeper_pid, libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &sleeper_pid.to_string(), "/T", "/F"])
            .output();
    }

    // Restart on the same root: stale state is recovered and the orphan is journaled.
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c2 = Client::connect_local(&root).unwrap();
    let mut sub = c2.subscribe(Some(0), None).unwrap();
    let mut kinds = Vec::new();
    while let Ok(item) = sub.next(Duration::from_millis(250)) {
        match item {
            StreamItem::Event(e) => kinds.push(e.kind),
            StreamItem::Timeout | StreamItem::EndOfStream => break,
            StreamItem::Closed(_) => break,
        }
    }
    assert!(
        kinds.contains(&"process.recovered_orphaned".to_string()),
        "crash orphan was not recovered: {kinds:?}"
    );
    assert_eq!(
        c2.request("runtime.status", json!({})).unwrap()["state"],
        "running"
    );
    let backups = list_backups(&root).unwrap();
    assert!(backups.iter().any(|b| b.id == backup));
    assert!(
        tango_swarm::backup::verify_backup(&root, &backup)
            .unwrap()
            .ok
    );
    // Delivery history survives the crash and restore preparation.
    let sw = c2
        .request("swarm.get", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert!(sw["tasks"][0]["status"] == "completed" || sw["swarm"]["state"] == "completed");
    let db = Store::open_readonly(&root.db_path()).unwrap();
    let unknown: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM supervised_processes WHERE state='unknown'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(unknown >= 1);
    let shadow = tango_swarm::restore::prepare_shadow(&root, &backup, None).unwrap();
    assert!(shadow.ok, "{:?}", shadow.errors);
    let _: Value = sw;
    drop(sub);
    c2.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();

    // Activate the verified shadow and boot a real Runtime on it: the recovered delivery
    // history is queryable, not merely present in the offline report.
    let activated = tango_swarm::restore::activate_shadow(&root, &shadow.shadow_id).unwrap();
    assert!(activated.activated);
    let srv_restored =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let restored = Client::connect_local(&root).unwrap();
    assert_eq!(
        restored.request("runtime.status", json!({})).unwrap()["state"],
        "running"
    );
    let restored_swarm = restored
        .request("swarm.get", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(restored_swarm["swarm"]["goal"], "deliver and survive crash");
    let restored_tasks = restored
        .request("task.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert!(restored_tasks["tasks"].as_array().unwrap().len() >= 1);
    let restored_backups = list_backups(&root).unwrap();
    assert!(restored_backups.iter().any(|b| b.id == backup));
    restored
        .request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv_restored.wait().unwrap();
}
