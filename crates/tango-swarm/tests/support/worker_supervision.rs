mod common;
use common::{wait_until, TestRoot};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use std::time::Duration;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::{Child, Stdio};
#[cfg(unix)]
use std::time::Instant;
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
fn sustained_upstream_block_preserves_attempt_and_recovers_after_cooldown() {
    let t = TestRoot::new("infra-retry");
    let root = SwarmRoot::at(t.path.join("runtime"));
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm = c.request("swarm.create", json!({
        "goal":"infra retry","autoTeam":false,"autonomy":"guarded","budgetCny":10
    })).unwrap()["swarmId"].clone();
    c.request("member.add", json!({
        "swarmId":swarm,"role":"implementer","name":"coder","capabilities":["code"]
    })).unwrap();
    let task = c.request("task.create", json!({
        "swarmId":swarm,"title":"work","requiredCapabilities":["code"]
    })).unwrap()["taskId"].clone();
    let first = c.request("task.get", json!({"taskId":task})).unwrap();
    let lease = &first["leases"][0];
    assert_eq!(first["task"]["attempt"], 1);

    // Workers cannot use arbitrary reasons to dodge ordinary task failures.
    let rejected = c.request("task.infrastructureFailure", json!({
        "leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"],"reasonCode":"unhappy"
    })).unwrap_err();
    assert!(rejected.message.contains("infrastructure"), "{rejected:?}");

    let blocked = c.request("task.infrastructureFailure", json!({
        "leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"],
        "reasonCode":"model_upstream_unavailable"
    })).unwrap();
    assert_eq!(blocked["autoRetry"], true, "{blocked}");
    assert_eq!(blocked["infrastructureFailures"], 1);
    assert_eq!(blocked["attemptPreserved"], true);
    let paused = c.request("task.get", json!({"taskId":task})).unwrap();
    assert_eq!(paused["task"]["status"], "paused");
    assert_eq!(paused["task"]["attempt"], 0, "outage must not consume an attempt");
    assert!(paused["task"]["leaseId"].is_null());
    assert_eq!(c.request("swarm.get", json!({"swarmId":swarm})).unwrap()["swarm"]["state"], "running",
        "one provider block must not pause the whole project");
    let audit = c.request("audit.query", json!({"swarmId":swarm,"limit":200})).unwrap();
    assert!(audit["events"].as_array().unwrap().iter().any(|e| e["kind"]=="task.infrastructure_blocked"));

    // Due cooldown returns the SAME attempt number under a fresh fenced lease.
    assert!(wait_until(|| {
        let now = c.request("task.get", json!({"taskId":task})).unwrap();
        now["task"]["status"] == "assigned"
            && now["task"]["leaseId"].as_str().is_some()
            && now["task"]["leaseId"] != lease["leaseId"]
    }, Duration::from_secs(9)), "task was not retried after the cooldown");
    let next = c.request("task.get", json!({"taskId":task})).unwrap();
    assert_eq!(next["task"]["attempt"], 1, "the preserved attempt is reused");
    let newest = next["leases"].as_array().unwrap().last().unwrap();
    assert!(newest["fencingToken"].as_i64().unwrap() > lease["fencingToken"].as_i64().unwrap());
    let audit = c.request("audit.query", json!({"swarmId":swarm,"limit":200})).unwrap();
    assert!(audit["events"].as_array().unwrap().iter().any(|e| {
        e["kind"]=="task.infrastructure_retrying" && e["payload"]["infrastructureFailures"]==1
    }));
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
    let workers = c.request("worker.list", json!({"swarmId":swarm})).unwrap();
    assert!(workers["workers"][0]["processId"].is_null(), "stale worker: {workers}");
    assert!(c.request("worker.spawn", spawn).is_err());
    c.request("swarm.resume", json!({"swarmId":swarm})).unwrap();
    assert_eq!(c.request("runtime.status", json!({})).unwrap()["activeProcesses"], 0,
        "resume must not replay arbitrary shell commands");
    assert_ne!(
        c.request("task.get", json!({"taskId":task})).unwrap()["task"]["leaseId"],
        lease["leaseId"]
    );
}

#[test]
fn resume_restarts_only_the_managed_agent_loop_after_pause() {
    let t = TestRoot::new("resume-agent");
    let root = SwarmRoot::at(t.path.join("runtime"));
    let c = tango_swarm::client::ensure_runtime_with_binary(
        &root, &SwarmConfig::default(), Some(&t.config_home()), Path::new(bin()),
    ).unwrap();
    struct Shutdown<'a>(&'a Client);
    impl Drop for Shutdown<'_> {
        fn drop(&mut self) { let _ = self.0.request("runtime.shutdown", json!({"graceMs":500})); }
    }
    let _guard = Shutdown(&c);
    // No task: an idle loop can prove readiness without making a model request.
    let created = c.request("swarm.create", json!({"goal":"resume fixture", "templateId":"software-delivery", "autoPlan":false})).unwrap();
    let id = &created["swarmId"];
    let mid = &created["template"]["members"][0]["memberId"];
    let query = json!({"swarmId":id});
    let member = || c.request("worker.list", query.clone()).unwrap()["workers"].as_array().unwrap()
        .iter().find(|m| m["memberId"] == *mid).unwrap().clone();
    let program = t.path.join(format!("tango{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(bin(), &program).unwrap();
    let first = c.request("worker.spawn", json!({"swarmId":id,"memberId":mid,
        "args":["worker","agent-loop","--root",root.path(),"--swarm",id,"--member",mid,"--program",program]})).unwrap();
    assert!(wait_until(|| member()["lastHeartbeatMs"].is_number(), Duration::from_secs(5)));
    c.request("swarm.pause",query.clone()).unwrap();
    assert!(wait_until(|| c.request("swarm.get",query.clone()).unwrap()["swarm"]["state"]=="paused",Duration::from_secs(5)));
    let paused = member();
    assert!(paused["processId"].is_null() && paused["lastHeartbeatMs"].is_null(), "{paused}");
    c.request("swarm.resume",query.clone()).unwrap();
    assert!(wait_until(|| {
        let m = member();
        m["processId"].is_string() && m["processId"] != first["processId"] && m["lastHeartbeatMs"].is_number()
    }, Duration::from_secs(5)), "resume did not restore worker: {}", member());
    assert_eq!(c.request("runtime.status",json!({})).unwrap()["activeProcesses"],1);
    c.request("worker.stop",json!({"memberId":mid})).unwrap();
    c.request("swarm.pause",query.clone()).unwrap();
    c.request("swarm.resume",query.clone()).unwrap();
    assert!(member()["processId"].is_null());
}

#[cfg(unix)]
#[test]
fn native_supervision_restarts_unexpectedly_exited_agent_loop() {
    let t = TestRoot::new("auto-restart-agent");
    let root = SwarmRoot::at(t.path.join("runtime"));
    let c = tango_swarm::client::ensure_runtime_with_binary(
        &root, &SwarmConfig::default(), Some(&t.config_home()), Path::new(bin()),
    ).unwrap();
    struct Shutdown<'a>(&'a Client);
    impl Drop for Shutdown<'_> {
        fn drop(&mut self) { let _ = self.0.request("runtime.shutdown", json!({"graceMs":500})); }
    }
    let _guard = Shutdown(&c);
    let created = c.request("swarm.create", json!({"goal":"auto restart fixture", "templateId":"software-delivery", "autoPlan":false})).unwrap();
    let id = &created["swarmId"];
    let mid = &created["template"]["members"][0]["memberId"];
    let query = json!({"swarmId":id});
    let member = || c.request("worker.list", query.clone()).unwrap()["workers"].as_array().unwrap()
        .iter().find(|m| m["memberId"] == *mid).unwrap().clone();
    let program = t.path.join(format!("tango{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(bin(), &program).unwrap();
    let first = c.request("worker.spawn", json!({"swarmId":id,"memberId":mid,
        "args":["worker","agent-loop","--root",root.path(),"--swarm",id,"--member",mid,"--program",program]})).unwrap();
    assert!(wait_until(|| member()["lastHeartbeatMs"].is_number(), Duration::from_secs(5)));
    let pid = first["pid"].as_i64().unwrap() as i32;
    let rc = unsafe { libc::kill(pid, libc::SIGKILL) };
    assert_eq!(rc, 0, "kill fixture agent loop");
    assert!(wait_until(|| {
        let m = member();
        m["processId"].is_string() && m["processId"] != first["processId"] && m["lastHeartbeatMs"].is_number()
    }, Duration::from_secs(7)), "native supervision did not restart worker: {}", member());
    let audit = c.request("audit.query", json!({"swarmId":id,"limit":200})).unwrap();
    let events = audit["events"].as_array().unwrap();
    assert!(events.iter().any(|e| e["kind"] == "member.worker_auto_restart"
        && e["payload"]["previousProcessId"] == first["processId"]), "{events:?}");
    c.request("worker.stop", json!({"memberId":mid})).unwrap();
}

#[test]
fn tui_workflow_rpc_preview_create_issue_edit_worker_failure_finish_accept() {
    let t = TestRoot::new("tui-workflow");
    let root = SwarmRoot::at(t.path.join("runtime"));
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let defined = c.request("swarm.define", json!({
        "goal":"TUI workflow verification","autonomy":"guarded","budgetCny":10,
        "acceptance":[{"text":"deliverable reviewed"}]
    })).unwrap();
    assert_eq!(defined["budgetProposal"]["confirmed"], true);
    assert_eq!(defined["permissionBoundary"]["granted"], false);
    let mut args = json!({"autonomy":"guarded","budgetCny":10,"creationSource":"tui"});
    for key in ["goal","acceptance","topology","maxMembers","maxConcurrency","maxAttempts","autoPlan","autoTeam","mode","tasks"] {
        if !defined["definition"][key].is_null() { args[key] = defined["definition"][key].clone(); }
    }
    let created = c.request("swarm.create", args).unwrap();
    let sid = created["swarmId"].as_str().unwrap();
    // Failure path must be explicit, not a fake running Worker.
    let failed = c.request("swarm.launchWorkers", json!({"swarmId":sid})).unwrap_err();
    assert!(failed.message.contains("software-delivery") || failed.message.contains("model route"), "{failed:?}");
    // `issue` path: real task + capability requirements, editable metadata.
    let task = c.request("task.create", json!({
        "swarmId":sid,"title":"First task","description":"from TUI","requiredCapabilities":["code"]
    })).unwrap()["taskId"].as_str().unwrap().to_string();
    let edited = c.request("task.update", json!({
        "taskId":task,"title":"First task revised","description":"edited in TUI","changedBy":"tui-owner"
    })).unwrap();
    assert_eq!(edited["title"], "First task revised");
    let view = c.request("task.get", json!({"taskId":task})).unwrap();
    assert_eq!(view["task"]["description"], "edited in TUI");
    let before = c.request("swarm.finishPreview", json!({"swarmId":sid})).unwrap();
    assert_eq!(before["readyToDeliver"], false);
    assert_eq!(before["incompleteTasks"].as_array().unwrap().len(), 1);
    // `accept` path records a trusted user decision and evidence.
    let criterion = defined["definition"]["acceptance"][0]["id"].as_str().unwrap().to_string();
    c.request("acceptance.evaluate", json!({
        "swarmId":sid,"criterionId":criterion,"status":"satisfied","evaluatedBy":"user",
        "evidence":{"confirmedByUser":true,"acceptedBy":"tui-owner","note":"checked output"}
    })).unwrap();
    let after = c.request("swarm.finishPreview", json!({"swarmId":sid})).unwrap();
    assert_eq!(after["pendingAcceptance"], 0);
    assert_eq!(after["readyToDeliver"], false, "unfinished task still blocks delivery");
    assert!(after["nextActions"].as_array().unwrap().iter().any(|a| a.as_str().unwrap().contains("continue tasks")));
    let _ = c.request("runtime.shutdown", json!({"graceMs":200}));
    drop(c);
    let _ = srv.wait();
}

#[test]
fn runtime_status_reports_started_binary_identity() {
    let t = TestRoot::new("identity-upgrade");
    let root = SwarmRoot::at(t.path.join("runtime"));
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let status = c.request("runtime.status", json!({})).unwrap();
    assert!(status["executable"].as_str().is_some_and(|p| !p.is_empty()), "{status}");
    assert_eq!(status["binarySha256"].as_str().map(str::len), Some(64), "{status}");
    assert!(status["executableModifiedAtMs"].as_u64().is_some());
    assert_eq!(status["runtimeVersion"], env!("CARGO_PKG_VERSION"));
    let _ = c.request("runtime.shutdown", json!({"graceMs":200}));
    drop(c);
    let _ = srv.wait();
}

#[test]
fn worker_diagnose_checks_real_process_heartbeat_and_launch_action() {
    let t = TestRoot::new("diagnose-worker");
    let root = SwarmRoot::at(t.path.join("runtime"));
    let c = tango_swarm::client::ensure_runtime_with_binary(
        &root, &SwarmConfig::default(), Some(&t.config_home()), Path::new(bin()),
    ).unwrap();
    struct Shutdown<'a>(&'a Client);
    impl Drop for Shutdown<'_> {
        fn drop(&mut self) { let _ = self.0.request("runtime.shutdown", json!({"graceMs":500})); }
    }
    let _guard = Shutdown(&c);
    let created = c.request("swarm.create", json!({"goal":"diagnose fixture", "templateId":"software-delivery", "autoPlan":false})).unwrap();
    let id = &created["swarmId"];
    let mid = &created["template"]["members"][0]["memberId"];
    let query = json!({"swarmId":id});
    let before = c.request("worker.diagnose", query.clone()).unwrap();
    assert_eq!(before["healthy"], false);
    let member = before["members"].as_array().unwrap().iter().find(|m| m["memberId"] == *mid).unwrap();
    assert!(member["issues"].as_array().unwrap().iter().any(|i| i["code"]=="worker_not_running"), "{member}");
    assert!(before["actions"].as_array().unwrap().iter().any(|a| a.as_str().unwrap().starts_with("swarm launch")));
    let program = t.path.join(format!("tango{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(bin(), &program).unwrap();
    let first = c.request("worker.spawn", json!({"swarmId":id,"memberId":mid,
        "args":["worker","agent-loop","--root",root.path(),"--swarm",id,"--member",mid,"--program",program]})).unwrap();
    assert!(wait_until(|| member_diag(&c, &query, mid)["processState"] == "running"
        && member_diag(&c, &query, mid)["lastHeartbeatMs"].is_number(), Duration::from_secs(5)));
    let healthy = member_diag(&c, &query, mid);
    assert_eq!(healthy["issues"], json!([]), "{healthy}");
    assert_eq!(healthy["processId"], first["processId"]);
    assert!(healthy["pid"].as_u64().is_some());
    c.request("worker.stop", json!({"memberId":mid})).unwrap();
    assert!(wait_until(|| member_diag(&c, &query, mid)["issues"].as_array().unwrap()
        .iter().any(|i| i["code"]=="worker_not_running"), Duration::from_secs(5)));
    let repaired = c.request("worker.repairStaleBindings", query.clone()).unwrap();
    assert_eq!(repaired["count"], 0, "no live or stale binding was disturbed: {repaired}");
}

fn member_diag(c: &Client, query: &Value, mid: &Value) -> Value {
    c.request("worker.diagnose", query.clone()).unwrap()["members"].as_array().unwrap()
        .iter().find(|m| m["memberId"] == *mid).unwrap().clone()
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
        // MSYS2 git cannot initialize inside the Windows AppContainer
        // (STATUS_DLL_INIT_FAILED); write with a cmd builtin and rely on the
        // worker driver's automatic worktree snapshot/commit.
        "echo managed> work.txt"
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
        panic!("managed worker loop did not complete the task: task={detail} workers={workers}");
    }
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


#[cfg(unix)]
struct ServerGuard {
    root_path: PathBuf,
    server: Option<RunningServer>,
}

#[cfg(unix)]
impl ServerGuard {
    fn start(root_path: PathBuf) -> Self {
        let root = SwarmRoot::at(&root_path);
        let server =
            RunningServer::start(ServerOptions::new(root, SwarmConfig::default())).unwrap();
        Self {
            root_path,
            server: Some(server),
        }
    }

    fn client(&self) -> Client {
        Client::connect_local(&SwarmRoot::at(&self.root_path)).unwrap()
    }

    fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        if let Some(server) = self.server.take() {
            if let Ok(client) = Client::connect_local(&SwarmRoot::at(&self.root_path)) {
                let _ = client.request_with_timeout(
                    "runtime.shutdown",
                    json!({ "graceMs": 200 }),
                    Duration::from_secs(2),
                );
            }
            let _ = server.wait();
        }
    }
}

#[cfg(unix)]
impl Drop for ServerGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(unix)]
struct ProcessGuard {
    child: Option<Child>,
    pgid: i32,
    extra_pids: Vec<i32>,
}

#[cfg(unix)]
impl ProcessGuard {
    fn launch(mut command: Command) -> Self {
        use std::os::unix::process::CommandExt;
        // SAFETY: only async-signal-safe setsid() runs between fork and exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = command.spawn().expect("spawn worker process");
        let pgid = child.id() as i32;
        Self {
            child: Some(child),
            pgid,
            extra_pids: Vec::new(),
        }
    }

    fn add_pid(&mut self, pid: i32) {
        if pid > 0 && !self.extra_pids.contains(&pid) {
            self.extra_pids.push(pid);
        }
    }

    fn has_exited(&mut self) -> bool {
        match self.child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(Some(_))),
            None => true,
        }
    }
}

#[cfg(unix)]
impl Drop for ProcessGuard {
    fn drop(&mut self) {
        if self.pgid > 0 {
            unsafe {
                libc::kill(-self.pgid, libc::SIGKILL);
            }
        }
        for pid in &self.extra_pids {
            if *pid > 0 {
                unsafe {
                    libc::kill(*pid, libc::SIGKILL);
                }
            }
        }
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(unix)]
fn read_pid(path: &Path) -> Option<i32> {
    std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|pid| *pid > 0)
}

#[cfg(unix)]
fn pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(unix)]
fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

#[cfg(unix)]
struct TaskFixture {
    worktree: PathBuf,
    swarm_id: String,
    member_id: String,
    task_id: String,
    lease_id: String,
    fencing_token: i64,
    initial_head: String,
}

#[cfg(unix)]
fn setup_repo_task(
    c: &Client,
    t: &TestRoot,
    root_path: &Path,
    goal: &str,
    task_budget: Option<f64>,
) -> TaskFixture {
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("app.txt"), "v0\n").unwrap();
    std::fs::write(repo.join("writing"), "seed\n").unwrap();
    git(&repo, &["add", "app.txt", "writing"]);
    git(&repo, &["commit", "-m", "initial"]);

    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": goal,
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
                "name": "writer",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let mut task_params = json!({
        "swarmId": swarm_id,
        "title": "continuous writer task",
        "description": "write until stopped",
        "risk": "low",
        "requiredCapabilities": ["code"],
    });
    if let Some(budget) = task_budget {
        task_params["budgetCny"] = json!(budget);
    }
    let task_id = c
        .request("task.create", task_params)
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let worktree_response = c
        .request("worktree.create", json!({ "taskId": task_id }))
        .unwrap();
    let relative = worktree_response["worktreePath"].as_str().unwrap();
    let worktree = if Path::new(relative).is_absolute() {
        PathBuf::from(relative)
    } else {
        root_path.join(relative)
    };
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let lease_id = detail["task"]["leaseId"]
        .as_str()
        .or_else(|| detail["leases"][0]["leaseId"].as_str())
        .unwrap()
        .to_string();
    let fencing_token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    let initial_head = git(&worktree, &["rev-parse", "HEAD"]);
    TaskFixture {
        worktree,
        swarm_id,
        member_id,
        task_id,
        lease_id,
        fencing_token,
        initial_head,
    }
}

#[cfg(unix)]
fn isolated_tango_home(t: &TestRoot) -> PathBuf {
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    for file in [
        "env",
        "models.json",
        "gateways.json",
        "config.json",
        "local-models.json",
    ] {
        std::fs::write(home.join(file), "{}\n").unwrap();
    }
    home
}

#[cfg(unix)]
#[test]
fn standalone_worker_run_stops_descendant_writer_before_swarm_pause_completes() {
    let t = TestRoot::new("standalone-pause");
    let server = ServerGuard::start(t.path.join("runtime"));
    let root_path = t.path.join("runtime");
    let c = server.client();
    let fx = setup_repo_task(&c, &t, &root_path, "standalone pause writer", None);
    let writing = fx.worktree.join("writing");
    let descendant_pid_file = fx.worktree.join("descendant.pid");
    let seed_len = file_len(&writing);
    assert!(seed_len > 0, "writing fixture should exist before worker starts");

    // Standalone `worker run` (not runtime-supervised): its shell command spawns a
    // descendant writer tree that keeps appending to the existing tracked file.
    let command = "( i=0; while [ $i -lt 800 ]; do echo x >> writing; i=$((i+1)); sleep 0.02; done ) & echo $! > descendant.pid; wait";
    let mut worker_cmd = Command::new(bin());
    worker_cmd
        .args([
            "worker",
            "run",
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            &fx.swarm_id,
            "--member",
            &fx.member_id,
            "--command",
            command,
        ])
        .env("TANGO_HOME", isolated_tango_home(&t));
    let mut worker = ProcessGuard::launch(worker_cmd);

    assert!(
        wait_until(
            || file_len(&writing) > seed_len && read_pid(&descendant_pid_file).is_some(),
            Duration::from_secs(5)
        ),
        "standalone writer tree never started writing"
    );
    let descendant = read_pid(&descendant_pid_file).expect("descendant pid");
    worker.add_pid(descendant);
    assert!(pid_alive(descendant), "descendant writer should be running");

    let pause = c
        .request(
            "swarm.pause",
            json!({ "swarmId": fx.swarm_id, "graceMs": 10_000 }),
        )
        .unwrap();
    assert_eq!(pause["state"], "pause_requested");

    let mut saw_pause_requested = false;
    let mut final_state = String::new();
    let deadline = Instant::now() + Duration::from_secs(13);
    while Instant::now() < deadline {
        let state = c
            .request("swarm.get", json!({ "swarmId": fx.swarm_id }))
            .unwrap()["swarm"]["state"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if state == "pause_requested" {
            saw_pause_requested = true;
        }
        if state == "paused" {
            final_state = state;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(saw_pause_requested, "must observe pause_requested before paused");
    assert_eq!(
        final_state, "paused",
        "swarm did not reach paused after standalone worker stopped"
    );

    let events = c
        .request(
            "audit.query",
            json!({ "swarmId": fx.swarm_id, "limit": 1000 }),
        )
        .unwrap();
    let event_list = events["events"].as_array().unwrap();
    let requested_event = event_list
        .iter()
        .find(|event| event["kind"] == "swarm.pause_requested")
        .expect("swarm.pause_requested event");
    let paused_event = event_list
        .iter()
        .find(|event| event["kind"] == "swarm.paused")
        .expect("swarm.paused event");
    assert!(
        requested_event["seq"].as_u64().unwrap() < paused_event["seq"].as_u64().unwrap(),
        "pause_requested must precede paused"
    );
    assert_eq!(
        paused_event["payload"]["timedOut"], false,
        "pause must complete after the worker stops, not by grace timeout: {paused_event}"
    );

    // The descendant writer tree must already be stopped when paused is published.
    assert!(
        wait_until(|| !pid_alive(descendant), Duration::from_secs(1)),
        "descendant writer {descendant} was still alive after swarm paused"
    );
    let stopped_size = file_len(&writing);
    assert!(
        !wait_until(
            || file_len(&writing) != stopped_size,
            Duration::from_millis(300)
        ),
        "writer kept growing after swarm paused"
    );
    assert!(
        wait_until(|| worker.has_exited(), Duration::from_secs(3)),
        "standalone worker run did not exit after pause"
    );
    assert_eq!(
        git(&fx.worktree, &["rev-parse", "HEAD"]),
        fx.initial_head,
        "paused standalone worker must not leave a stale commit"
    );
    let detail = c
        .request("task.get", json!({ "taskId": fx.task_id }))
        .unwrap();
    assert!(
        detail["deliverables"]
            .as_array()
            .map(|items| items.is_empty())
            .unwrap_or(true),
        "paused standalone worker must not record a stale deliverable: {detail}"
    );

    server.shutdown();
}

#[cfg(unix)]
#[test]
fn standalone_worker_refuses_to_spawn_without_writer_registration() {
    let t = TestRoot::new("standalone-unregistered");
    let server = ServerGuard::start(t.path.join("runtime"));
    let root_path = t.path.join("runtime");
    let c = server.client();
    let fx = setup_repo_task(&c, &t, &root_path, "standalone unregistered", None);
    let marker = fx.worktree.join("worker-was-spawned");
    let holder = c
        .request(
            "worker.writerBegin",
            json!({
                "swarmId": fx.swarm_id,
                "memberId": fx.member_id,
                "taskId": fx.task_id,
                "leaseId": fx.lease_id,
                "fencingToken": fx.fencing_token,
            }),
        )
        .unwrap()["writerId"]
        .as_str()
        .unwrap()
        .to_string();
    let mut worker_cmd = Command::new(bin());
    worker_cmd
        .args([
            "worker",
            "run",
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            &fx.swarm_id,
            "--member",
            &fx.member_id,
            "--command",
            "echo ran > worker-was-spawned",
        ])
        .env("TANGO_HOME", isolated_tango_home(&t));
    let mut worker = ProcessGuard::launch(worker_cmd);
    assert!(
        wait_until(|| worker.has_exited(), Duration::from_secs(5)),
        "worker must fail closed when writer registration is refused"
    );
    assert!(
        !marker.exists(),
        "child command ran despite rejected writer registration"
    );
    assert_eq!(git(&fx.worktree, &["rev-parse", "HEAD"]), fx.initial_head);
    c.request("worker.writerEnd", json!({ "writerId": holder }))
        .unwrap();
    server.shutdown();
}

#[cfg(unix)]
#[test]
fn zero_grace_pause_waits_for_standalone_writer_tree_stop() {
    let t = TestRoot::new("standalone-zero-grace");
    let server = ServerGuard::start(t.path.join("runtime"));
    let root_path = t.path.join("runtime");
    let c = server.client();
    let fx = setup_repo_task(&c, &t, &root_path, "zero grace standalone writer", None);
    let writing = fx.worktree.join("writing");
    let pid_file = fx.worktree.join("descendant.pid");
    let seed_len = file_len(&writing);
    let command = "( i=0; while [ $i -lt 800 ]; do echo x >> writing; i=$((i+1)); sleep 0.02; done ) & echo $! > descendant.pid; wait";
    let mut worker_cmd = Command::new(bin());
    worker_cmd
        .args([
            "worker",
            "run",
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            &fx.swarm_id,
            "--member",
            &fx.member_id,
            "--command",
            command,
        ])
        .env("TANGO_HOME", isolated_tango_home(&t));
    let mut worker = ProcessGuard::launch(worker_cmd);
    assert!(
        wait_until(
            || file_len(&writing) > seed_len && read_pid(&pid_file).is_some(),
            Duration::from_secs(5)
        ),
        "standalone writer tree never started"
    );
    let descendant = read_pid(&pid_file).expect("descendant pid");
    worker.add_pid(descendant);
    let pause = c
        .request("swarm.pause", json!({ "swarmId": fx.swarm_id }))
        .unwrap();
    assert_eq!(
        pause["state"], "pause_requested",
        "an active registered writer must prevent immediate paused"
    );
    assert!(wait_until(
        || c.request("swarm.get", json!({ "swarmId": fx.swarm_id })).unwrap()["swarm"]["state"]
            == "paused",
        Duration::from_secs(8)
    ));
    assert!(
        wait_until(|| !pid_alive(descendant), Duration::from_secs(2)),
        "descendant writer survived zero-grace pause"
    );
    let stopped_size = file_len(&writing);
    assert!(
        !wait_until(
            || file_len(&writing) != stopped_size,
            Duration::from_millis(300)
        ),
        "writer kept growing after zero-grace pause completed"
    );
    assert!(wait_until(
        || worker.has_exited(),
        Duration::from_secs(3)
    ));
    assert_eq!(git(&fx.worktree, &["rev-parse", "HEAD"]), fx.initial_head);
    server.shutdown();
}

#[cfg(unix)]
fn run_worker_agent_invalidation(t: &TestRoot, mode: &str) {
    use std::os::unix::fs::PermissionsExt;

    let server = ServerGuard::start(t.path.join("runtime"));
    let root_path = t.path.join("runtime");
    let c = server.client();
    let task_budget = if mode == "budget" { Some(1.0) } else { None };
    let fx = setup_repo_task(
        &c,
        t,
        &root_path,
        &format!("worker agent {mode} invalidation"),
        task_budget,
    );
    let writing = fx.worktree.join("writing");
    let descendant_pid_file = fx.worktree.join("descendant.pid");
    let seed_len = file_len(&writing);
    assert!(seed_len > 0, "writing fixture should exist before agent starts");

    // Fake default `tango` executable resolved from PATH (--program omitted). It spawns a
    // descendant writer tree that grows the existing tracked file, then would leave a stale
    // edit behind if allowed to finish.
    let fake_bin = t.path.join("fake-bin");
    std::fs::create_dir_all(&fake_bin).unwrap();
    let fake_tango = fake_bin.join("tango");
    std::fs::write(
        &fake_tango,
        r#"#!/bin/sh
set -e
( i=0; while [ $i -lt 350 ]; do echo x >> writing; i=$((i+1)); sleep 0.02; done ) &
echo $! > descendant.pid
wait
printf 'stale-agent\n' > app.txt
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake_tango, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path_env = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let mut worker_cmd = Command::new(bin());
    worker_cmd
        .args([
            "worker",
            "agent",
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            &fx.swarm_id,
            "--member",
            &fx.member_id,
            "--model",
            "test/model",
        ])
        .env("PATH", &path_env)
        .env("TANGO_HOME", isolated_tango_home(t));
    let mut worker = ProcessGuard::launch(worker_cmd);

    assert!(
        wait_until(
            || file_len(&writing) > seed_len && read_pid(&descendant_pid_file).is_some(),
            Duration::from_secs(5)
        ),
        "existing writing file never grew under worker agent"
    );
    let descendant = read_pid(&descendant_pid_file).expect("descendant pid");
    worker.add_pid(descendant);
    assert!(pid_alive(descendant), "descendant writer should be running");

    if mode == "release" {
        let released = c
            .request(
                "task.release",
                json!({
                    "leaseId": fx.lease_id,
                    "fencingToken": fx.fencing_token,
                }),
            )
            .unwrap();
        assert_eq!(released["status"], "rework");
    } else {
        let recorded = c
            .request(
                "cost.record",
                json!({
                    "swarmId": fx.swarm_id,
                    "memberId": fx.member_id,
                    "taskId": fx.task_id,
                    "amountCny": 1.0,
                    "kind": "model",
                }),
            )
            .unwrap();
        assert_eq!(recorded["taskSpentCny"], 1.0);
    }

    // Verify the lease was actually invalidated, not merely that the RPC returned.
    let detail = c
        .request("task.get", json!({ "taskId": fx.task_id }))
        .unwrap();
    let old_lease = detail["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|lease| lease["leaseId"] == fx.lease_id.as_str())
        .expect("old lease row");
    let expected_status = if mode == "release" { "released" } else { "revoked" };
    assert_eq!(
        old_lease["status"], expected_status,
        "old lease must be {expected_status} after {mode}: {old_lease}"
    );
    let renew = c.request(
        "lease.renew",
        json!({
            "leaseId": fx.lease_id,
            "fencingToken": fx.fencing_token,
            "ttlMs": 5000,
        }),
    );
    assert!(
        renew.is_err(),
        "invalidated lease must reject renewal after {mode}: {renew:?}"
    );

    assert!(
        wait_until(|| worker.has_exited(), Duration::from_secs(12)),
        "standalone worker agent kept running after {mode} invalidated its lease"
    );
    let after_exit = file_len(&writing);
    assert!(
        !wait_until(
            || file_len(&writing) != after_exit,
            Duration::from_millis(400)
        ),
        "writer kept growing after worker exit ({mode})"
    );
    assert!(
        wait_until(|| !pid_alive(descendant), Duration::from_secs(1)),
        "descendant writer {descendant} survived worker exit ({mode})"
    );
    assert_eq!(
        git(&fx.worktree, &["rev-parse", "HEAD"]),
        fx.initial_head,
        "stale commit was created after {mode} invalidated the lease"
    );
    let log = git(&fx.worktree, &["log", "--format=%s", "-n", "5"]);
    assert!(
        !log.contains("swarm worker task"),
        "stale worker commit found in log after {mode}: {log}"
    );
    assert_eq!(
        std::fs::read_to_string(fx.worktree.join("app.txt")).unwrap(),
        "v0\n",
        "stale agent edit was committed or left after {mode}"
    );
    let finished = c
        .request("task.get", json!({ "taskId": fx.task_id }))
        .unwrap();
    assert!(
        finished["deliverables"]
            .as_array()
            .map(|items| items.is_empty())
            .unwrap_or(true),
        "stale deliverable recorded after {mode}: {finished}"
    );
    assert_ne!(
        finished["task"]["status"], "completed",
        "invalidated lease must not complete the task after {mode}: {finished}"
    );
    let deliverable_events = c
        .request(
            "audit.query",
            json!({ "swarmId": fx.swarm_id, "kind": "deliverable.added", "limit": 20 }),
        )
        .unwrap();
    assert!(
        deliverable_events["events"]
            .as_array()
            .map(|items| items.is_empty())
            .unwrap_or(true),
        "stale deliverable.added event after {mode}: {deliverable_events}"
    );

    server.shutdown();
}

#[cfg(unix)]
#[test]
fn worker_agent_default_fake_executable_stops_tree_on_task_release() {
    let t = TestRoot::new("agent-release");
    run_worker_agent_invalidation(&t, "release");
}

#[cfg(unix)]
#[test]
fn worker_agent_default_fake_executable_stops_tree_on_budget_exhaustion() {
    let t = TestRoot::new("agent-budget");
    run_worker_agent_invalidation(&t, "budget");
}
