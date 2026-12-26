mod common;
use common::{wait_until, TestRoot};
use serde_json::{json, Value};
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
fn pause_waits_for_the_supervised_writer_tree_before_releasing_the_workspace() {
    let t = TestRoot::new("pause-writer");
    let root = SwarmRoot::at(t.path.join("runtime"));
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm = c
        .request(
            "swarm.create",
            json!({"goal":"pause writer","autoTeam":false,"autonomy":"guarded","budgetCny":10}),
        )
        .unwrap()["swarmId"]
        .clone();
    let member = c
        .request(
            "member.add",
            json!({"swarmId":swarm,"role":"implementer","name":"writer","capabilities":["code"]}),
        )
        .unwrap()["memberId"]
        .clone();
    let task = c
        .request(
            "task.create",
            json!({"swarmId":swarm,"title":"write","requiredCapabilities":["code"]}),
        )
        .unwrap()["taskId"]
        .clone();
    let lease = c.request("task.get", json!({"taskId":task})).unwrap()["leases"][0].clone();
    // Use a child writer, not just the supervised leader. It must survive until actively stopped.
    let (program, args) = if cfg!(windows) {
        ("cmd.exe",json!(["/C","powershell -NoProfile -Command \"while ($true) { Add-Content -Path writing -Value x; Start-Sleep -Milliseconds 30 }\""]))
    } else {
        ("/bin/sh",json!(["-c","(n=0; while [ $n -lt 300 ]; do echo x >> writing; n=$((n+1)); sleep 0.03; done) & wait"]))
    };
    let spawn =
        json!({"swarmId":swarm,"memberId":member,"program":program,"args":args,"cwd":t.path});
    let process = c.request("worker.spawn", spawn.clone()).unwrap();
    let size = || {
        std::fs::metadata(t.path.join("writing"))
            .map(|m| m.len())
            .unwrap_or(0)
    };
    assert!(
        wait_until(|| size() > 4, Duration::from_secs(5)),
        "writer never started"
    );
    let pause = c
        .request("swarm.pause", json!({"swarmId":swarm,"graceMs":300}))
        .unwrap();
    assert_eq!(pause["state"], "pause_requested");
    let ack = c
        .request(
            "lease.pauseAck",
            json!({"leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"]}),
        )
        .unwrap();
    assert_eq!(
        ack["swarmState"], "pause_requested",
        "lease acknowledgement is not proof of process exit"
    );
    assert!(c.request("swarm.resume", json!({"swarmId":swarm})).is_err());
    assert!(wait_until(
        || c.request("swarm.get", json!({"swarmId":swarm})).unwrap()["swarm"]["state"] == "paused",
        Duration::from_secs(6)
    ));
    let events = c.request("audit.query", json!({"limit":500})).unwrap();
    let process_id = process["processId"].as_str().unwrap();
    let process_stop_seq = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "process.stopped" && e["payload"]["processId"] == process_id)
        .expect("worker process stopped event")["seq"]
        .as_u64()
        .unwrap();
    let paused_seq = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| {
            e["kind"] == "swarm.paused"
                && e["payload"]["swarmId"] == swarm
                && e["payload"]["timedOut"] == true
        })
        .expect("timed-out swarm paused event")["seq"]
        .as_u64()
        .unwrap();
    assert!(process_stop_seq < paused_seq);
    let stopped = size();
    assert!(
        !wait_until(|| size() != stopped, Duration::from_millis(250)),
        "descendant wrote after paused"
    );
    assert_eq!(
        c.request("runtime.status", json!({})).unwrap()["activeProcesses"],
        0
    );
    assert!(c.request("worker.spawn", spawn).is_err());
    c.request("swarm.resume", json!({"swarmId":swarm})).unwrap();
    assert_ne!(
        c.request("task.get", json!({"taskId":task})).unwrap()["task"]["leaseId"],
        lease["leaseId"]
    );
}

#[test]
fn runtime_spawns_supervises_and_stops_worker_loop_process() {
    let t = TestRoot::new("worker-sup");
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("work.txt"), "start\n").unwrap();
    git(&repo, &["add", "work.txt"]);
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
                "goal": "managed worker delivery",
                "autonomy": "autonomous",
                "budgetCny": 40,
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
                "name": "managed-worker",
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
                "title": "managed change",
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
        "echo managed> work.txt && git add work.txt && git -c user.name=w -c user.email=w@local commit -m \"managed worker change\""
    } else {
        "printf 'managed\\n' > work.txt && git add work.txt && git -c user.name=w -c user.email=w@local commit -m 'managed worker change'"
    };
    let spawn = c
        .request(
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
    let process_id = spawn["processId"].as_str().unwrap().to_string();
    assert!(spawn["pid"].as_u64().unwrap() > 0);

    // Duplicate spawn for the same active member is rejected.
    let duplicate = c
        .request(
            "worker.spawn",
            json!({
                "swarmId": swarm_id,
                "memberId": member_id,
                "program": bin(),
                "args": ["worker", "run"],
            }),
        )
        .unwrap_err();
    assert_eq!(duplicate.code, tango_swarm::protocol::ErrorCode::Conflict);

    let workers = c
        .request("worker.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(workers["workers"][0]["processId"], process_id);
    assert_eq!(
        c.request("runtime.status", json!({})).unwrap()["activeProcesses"],
        1
    );

    assert!(
        wait_until(
            || {
                c.request("task.get", json!({ "taskId": task_id }))
                    .map(|d| d["task"]["status"] == "completed")
                    .unwrap_or(false)
            },
            Duration::from_secs(10)
        ),
        "managed worker loop did not complete the task"
    );
    let processed = c
        .request("integration.process", json!({ "swarmId": swarm_id }))
        .unwrap();
    if let Some(results) = processed["results"].as_array() {
        for result in results {
            assert_eq!(result["status"], "merged");
        }
    }
    let branch = format!("swarm/{swarm_id}/integration");
    let queue = c
        .request("integration.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(queue["queue"][0]["status"], "merged");
    assert_eq!(
        git(&repo, &["show", &format!("{branch}:work.txt")]).trim(),
        "managed"
    );

    let stopped: Value = c
        .request(
            "worker.stop",
            json!({ "memberId": member_id, "graceMs": 500 }),
        )
        .unwrap();
    assert_eq!(stopped["stopped"], true);
    assert_eq!(stopped["processId"], process_id);
    assert!(wait_until(
        || {
            c.request("runtime.status", json!({}))
                .map(|s| s["activeProcesses"] == 0)
                .unwrap_or(false)
        },
        Duration::from_secs(5)
    ));
    let workers = c
        .request("worker.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert!(workers["workers"][0]["processId"].is_null());
    let process_records = srv.supervisor().list();
    let record = process_records
        .iter()
        .find(|r| r.id == process_id)
        .expect("supervisor record");
    assert!(
        matches!(
            record.state,
            tango_swarm::supervisor::ProcessState::Stopped
                | tango_swarm::supervisor::ProcessState::Exited
        ),
        "{:?}",
        record.state
    );
    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
