mod common;
use common::TestRoot;
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=test", "-c", "user.email=test@local"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success());
}

#[test]
fn owner_interrupt_rpc_waits_for_writer_exit_and_reuses_dirty_worktree() {
    let t = TestRoot::new("owner-interrupt");
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["commit", "--allow-empty", "-m", "initial"]);
    let runtime = t.path.join("runtime");
    let root = SwarmRoot::at(&runtime);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let rpc = |method: &str, params: Value| c.request(method, params).unwrap();
    let swarm = rpc(
        "swarm.create",
        json!({"goal":"interrupt", "autonomy":"guarded", "budgetCny":20,
            "projectRoot":repo, "baseRef":"main", "acceptance":[{"id":"a1","text":"done"}]}),
    )["swarmId"].clone();
    let member = rpc(
        "member.add",
        json!({"swarmId":swarm,"role":"implementer","name":"m1","capabilities":["code"]}),
    )["memberId"].clone();
    let task = rpc(
        "task.create",
        json!({"swarmId":swarm,"title":"local work","requiredCapabilities":["code"]}),
    )["taskId"].clone();
    let target = json!({"swarmId":swarm,"taskId":task});
    let detail = || rpc("task.get", json!({"taskId":task}));
    let wt = rpc("worktree.create", json!({"taskId":task}));
    let draft = runtime.join(wt["worktreePath"].as_str().unwrap()).join("draft");
    std::fs::write(&draft, "unfinished").unwrap();

    for steer in [true, false] {
        let before = detail();
        let lease = &before["task"]["leaseId"];
        let leases = before["leases"].as_array().unwrap();
        let old = leases.iter().find(|l| l["leaseId"] == *lease).unwrap();
        let token = old["fencingToken"].as_i64().unwrap();
        let fence = json!({"leaseId":lease,"fencingToken":token});
        let writer = rpc(
            "worker.writerBegin",
            json!({"swarmId":swarm,"taskId":task,"memberId":member,
                "leaseId":lease,"fencingToken":token}),
        );
        let id = json!({"writerId":writer["writerId"]});
        assert_eq!(rpc("worker.writerCheck", id.clone())["pauseRequested"], false);
        if steer {
            let sent = rpc(
                "message.direct",
                json!({"swarmId":swarm,"recipientMemberId":member,"taskId":task,
                    "kind":"steer","text":"check edge","idempotencyKey":"edge-1"}),
            );
            assert!(sent["messageId"].is_string());
        } else {
            assert_eq!(rpc("task.pause", target.clone())["status"], "paused");
        }
        let check = rpc("worker.writerCheck", id.clone());
        assert_eq!(check["pauseRequested"], true);
        assert_eq!(check["swarmState"], "running");
        rpc("lease.pauseAck", fence.clone());
        let held = detail();
        assert_eq!(held["task"]["status"], "paused");
        assert_eq!(held["leases"].as_array().unwrap().len(), leases.len());
        if !steer {
            // A pause ACK is not proof of writer exit.
            assert_eq!(
                c.request("task.humanTakeover", target.clone()).unwrap_err().code,
                tango_swarm::protocol::ErrorCode::Conflict
            );
        }
        rpc("worker.writerEnd", id);
        if !steer {
            let stopped = detail();
            assert_eq!(stopped["task"]["status"], "paused");
            assert!(stopped["task"]["leaseId"].is_null());
            let pack = rpc("task.humanTakeover", target.clone());
            assert_eq!(pack["workspaceKind"], "git");
            assert_eq!(pack["version"], 1);
            let mut back = json!({"swarmId":swarm,"taskId":task,"version":1,
                "outcome":"review","note":"unfinished draft","editorClosed":true});
            // Reconnect through a second client. A dirty review must roll back
            // without releasing the hold or publishing a deliverable.
            let peer = Client::connect_local(&root).unwrap();
            assert_eq!(
                peer.request("task.handback", back.clone()).unwrap_err().code,
                tango_swarm::protocol::ErrorCode::Conflict
            );
            assert!(peer.request("task.resume", target.clone()).is_err());
            assert!(peer.request("task.humanTakeover", target.clone()).is_err());
            let held = detail();
            assert_eq!(held["humanHandoff"]["endedAtMs"], Value::Null);
            assert_eq!(held["humanHandoff"]["version"], 1);
            assert_eq!(held["deliverables"], stopped["deliverables"]);
            assert_eq!(held["leases"], stopped["leases"]);
            back["outcome"] = json!("abandon");
            peer.request("task.handback", back.clone()).unwrap();
            assert!(c.request("task.handback", back).is_err());
            let released = detail();
            assert_eq!(released["humanHandoff"]["outcome"], "abandon");
            assert_eq!(released["task"]["status"], "paused");
            rpc("task.resume", target.clone());
        }
        let after = detail();
        assert_eq!(after["task"]["status"], "assigned");
        assert_eq!(after["task"]["assigneeMemberId"], member);
        assert_ne!(after["task"]["leaseId"], *lease);
        let active = after["leases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["leaseId"] == after["task"]["leaseId"])
            .unwrap();
        assert_eq!(active["status"], "active");
        assert!(active["fencingToken"].as_i64().unwrap() > token);
        assert_eq!(
            c.request("lease.renew", fence).unwrap_err().code,
            tango_swarm::protocol::ErrorCode::Conflict
        );
        assert_eq!(after["task"]["worktreePath"], wt["worktreePath"]);
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "unfinished");
    }
}

#[test]
fn goal_versioning_applies_impact_and_preserves_history() {
    let t = TestRoot::new("goal-versioning");
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    git(&repo, &["add", "README.md"]);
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
                "goal": "version one goal",
                "autonomy": "guarded",
                "budgetCny": 50,
                "projectRoot": repo.display().to_string(),
                "baseRef": "main",
                "acceptance": [{"id": "c1", "text": "old criterion", "required": true}],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let add_member = |name: &str| -> String {
        c.request(
            "member.add",
            json!({ "swarmId": swarm_id, "role": "implementer", "name": name, "capabilities": ["code"] }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string()
    };
    let m1 = add_member("m1");
    let task_a = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "task A active",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_b = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "task B completed",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let m2 = add_member("m2");
    let detail_b = c.request("task.get", json!({ "taskId": task_b })).unwrap();
    assert_eq!(detail_b["task"]["assigneeMemberId"], m2);
    let lease_b = detail_b["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["status"] == "active")
        .unwrap()["leaseId"]
        .as_str()
        .unwrap()
        .to_string();
    let token_b = detail_b["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["status"] == "active")
        .unwrap()["fencingToken"]
        .as_i64()
        .unwrap();
    let wt_b = c.request("worktree.create", json!({ "taskId": task_b })).unwrap();
    let wt_b_path = root_path.join(wt_b["worktreePath"].as_str().unwrap());
    std::fs::write(wt_b_path.join("done.txt"), "old delivery\n").unwrap();
    git(&wt_b_path, &["add", "done.txt"]);
    git(&wt_b_path, &["commit", "-m", "old delivery"]);
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_b,
            "leaseId": lease_b,
            "fencingToken": token_b,
            "kind": "commit",
            "summary": "old delivery",
            "evidence": {"selfCheck": "ok"},
        }),
    )
    .unwrap();
    assert_eq!(
        c.request(
            "task.complete",
            json!({ "leaseId": lease_b, "fencingToken": token_b }),
        )
        .unwrap()["status"],
        "completed"
    );
    // task C keeps member 2 busy so the impact pause path has an active lease.
    let task_c = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "task C to pause",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail_a = c.request("task.get", json!({ "taskId": task_a })).unwrap();
    let old_lease_a = detail_a["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["status"] == "active")
        .unwrap()["leaseId"]
        .as_str()
        .unwrap()
        .to_string();
    let old_token_a = detail_a["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["status"] == "active")
        .unwrap()["fencingToken"]
        .as_i64()
        .unwrap();
    assert_eq!(detail_a["task"]["assigneeMemberId"], m1);
    let detail_c = c.request("task.get", json!({ "taskId": task_c })).unwrap();
    assert_eq!(detail_c["task"]["assigneeMemberId"], m2);

    // Old evidence is satisfied under version 1, then retained in history after the update.
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": swarm_id,
            "criterionId": "c1",
            "status": "satisfied",
            "evaluatedBy": "user",
            "evidence": {"test": "old-suite"},
        }),
    )
    .unwrap();

    let updated = c
        .request(
            "swarm.setGoal",
            json!({
                "swarmId": swarm_id,
                "goal": "version two goal",
                "reason": "requirements changed",
                "changedBy": "local-user",
                "acceptance": [
                    {"id": "c2", "text": "new criterion", "required": true}
                ],
                "cancelTaskIds": [task_a],
                "pauseTaskIds": [task_c],
                "revalidateTaskIds": [task_b],
                "tasks": [
                    {"ref": "new", "title": "new goal task", "requiredCapabilities": ["code"]}
                ],
            }),
        )
        .unwrap();
    assert_eq!(updated["goalVersion"], 2);
    assert_eq!(updated["state"], "running");
    assert_eq!(updated["pausedForBudget"], false);
    assert_eq!(updated["impact"]["cancelledTasks"], json!([task_a]));
    assert_eq!(updated["impact"]["pausedTasks"], json!([task_c]));
    assert_eq!(updated["impact"]["revalidationTasks"], json!([task_b]));
    assert_eq!(updated["impact"]["addedTasks"].as_array().unwrap().len(), 1);
    let previous = &updated["impact"]["previousAcceptanceStates"];
    assert_eq!(previous[0]["criterionId"], "c1");
    assert_eq!(previous[0]["status"], "satisfied");
    assert_eq!(previous[0]["evidence"]["test"], "old-suite");

    let detail = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(detail["swarm"]["goal"], "version two goal");
    assert_eq!(detail["swarm"]["goalVersion"], 2);
    assert_eq!(detail["swarm"]["acceptance"][0]["id"], "c2");
    let states = detail["acceptanceStates"].as_array().unwrap();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0]["criterionId"], "c2");
    assert_eq!(states[0]["status"], "pending");

    let after_a = c.request("task.get", json!({ "taskId": task_a })).unwrap();
    assert_eq!(after_a["task"]["status"], "cancelled");
    assert!(after_a["leases"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["leaseId"] == old_lease_a.as_str() && l["status"] == "revoked"));
    let stale = c
        .request(
            "task.progress",
            json!({
                "leaseId": old_lease_a,
                "fencingToken": old_token_a,
                "stage": "progress",
                "message": "after goal change",
            }),
        )
        .unwrap_err();
    assert_eq!(stale.code, tango_swarm::protocol::ErrorCode::Conflict);

    let after_c = c.request("task.get", json!({ "taskId": task_c })).unwrap();
    assert_eq!(after_c["task"]["status"], "paused");
    let after_b = c.request("task.get", json!({ "taskId": task_b })).unwrap();
    assert_ne!(after_b["task"]["status"], "completed");
    assert_eq!(after_b["task"]["reviewPassed"], false);
    assert_eq!(after_b["deliverables"].as_array().unwrap().len(), 1);
    let added = updated["impact"]["addedTasks"][0]["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let added_detail = c.request("task.get", json!({ "taskId": added })).unwrap();
    assert_eq!(added_detail["task"]["title"], "new goal task");

    let history = c
        .request("swarm.goalHistory", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(history["currentVersion"], 2);
    let goals = history["goals"].as_array().unwrap();
    let v1 = goals.iter().find(|g| g["version"] == 1).unwrap();
    let v2 = goals.iter().find(|g| g["version"] == 2).unwrap();
    assert_eq!(v1["goal"], "version one goal");
    assert_eq!(v2["goal"], "version two goal");
    assert_eq!(v2["changedBy"], "local-user");
    assert_eq!(v2["reason"], "requirements changed");
    assert_eq!(v2["previousGoal"], "version one goal");
    assert_eq!(v2["previousAcceptanceStates"][0]["status"], "satisfied");

    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 1000 }))
        .unwrap();
    let events = audit["events"].as_array().unwrap();
    let kinds: Vec<String> = events
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    for expected in [
        "swarm.goal_updated",
        "task.cancelled",
        "task.paused",
        "task.revalidation_required",
        "swarm.planned",
    ] {
        assert!(kinds.contains(&expected.to_string()), "missing {expected}: {kinds:?}");
    }
    let goal_event = events
        .iter()
        .find(|e| e["kind"] == "swarm.goal_updated")
        .unwrap();
    assert_eq!(goal_event["payload"]["oldVersion"], 1);
    assert_eq!(goal_event["payload"]["newVersion"], 2);
    assert_eq!(
        goal_event["payload"]["previousAcceptanceStates"][0]["status"],
        "satisfied"
    );

    // Invalid impact plans are rejected atomically.
    let duplicate_impact = c
        .request(
            "swarm.setGoal",
            json!({
                "swarmId": swarm_id,
                "goal": "bad",
                "cancelTaskIds": [task_c],
                "pauseTaskIds": [task_c],
            }),
        )
        .unwrap_err();
    assert_eq!(duplicate_impact.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    let still = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(still["swarm"]["goalVersion"], 2);

    // A new goal whose estimated cost exceeds the hard budget pauses for authorization.
    let budgeted = c
        .request(
            "swarm.create",
            json!({ "goal": "small budget", "budgetCny": 5 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let paused = c
        .request(
            "swarm.setGoal",
            json!({
                "swarmId": budgeted,
                "goal": "much larger scope",
                "estimatedCostCny": 12,
            }),
        )
        .unwrap();
    assert_eq!(paused["goalVersion"], 2);
    assert_eq!(paused["pausedForBudget"], true);
    assert_eq!(paused["state"], "paused");
    let budget_events = c
        .request("audit.query", json!({ "swarmId": budgeted, "limit": 100 }))
        .unwrap();
    assert!(budget_events["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "swarm.paused"
            && e["payload"]["reason"] == "goal_budget_approval_required"));

    // Cancelled swarms reject goal changes.
    c.request("swarm.cancel", json!({ "swarmId": budgeted }))
        .unwrap();
    let cancelled_goal = c
        .request(
            "swarm.setGoal",
            json!({ "swarmId": budgeted, "goal": "too late" }),
        )
        .unwrap_err();
    assert_eq!(cancelled_goal.code, tango_swarm::protocol::ErrorCode::Conflict);
    let missing = c
        .request(
            "swarm.setGoal",
            json!({ "swarmId": "sw-missing", "goal": "x" }),
        )
        .unwrap_err();
    assert_eq!(missing.code, tango_swarm::protocol::ErrorCode::NotFound);
    let _: Value = json!({"checked": true});

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn goal_change_retains_action_ledger_and_pauses_for_new_permissions() {
    let t = common::TestRoot::new("goal-ledger-permission");
    let root = tango_swarm::paths::SwarmRoot::at(&t.path);
    let srv = tango_swarm::lifecycle::RunningServer::start(
        tango_swarm::lifecycle::ServerOptions::new(
            root.clone(),
            tango_swarm::config::SwarmConfig::default(),
        ),
    )
    .unwrap();
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": "v1", "autonomy": "guarded", "budgetCny": 10}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let action = c
        .request(
            "action.begin",
            json!({
                "swarmId": swarm_id,
                "actor": "worker-a",
                "actionKind": "draft.notify",
                "risk": "compensable",
                "idempotencyKey": "goal-notify-1",
            }),
        )
        .unwrap()["actionId"]
        .as_str()
        .unwrap()
        .to_string();
    let changed = c
        .request(
            "swarm.setGoal",
            json!({
                "swarmId": swarm_id,
                "goal": "v2 requiring cloud access",
                "reason": "scope expanded",
                "changedBy": "user",
                "requiredPermissions": ["cloud.deploy"],
            }),
        )
        .unwrap();
    assert_eq!(changed["pausedForPermissions"], true, "{changed}");
    assert_eq!(changed["state"], "paused");
    assert_eq!(changed["actionLedger"]["retainedActionIds"], json!([action]));
    let actions = c.request("action.list", json!({"swarmId": swarm_id})).unwrap();
    assert_eq!(actions["actions"].as_array().unwrap().len(), 1);
    assert_eq!(actions["actions"][0]["actionId"], action);
    let events = c
        .request("audit.query", json!({"swarmId": swarm_id, "limit": 500}))
        .unwrap();
    assert!(events["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "action_ledger.reconciled_goal_change"));
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn goal_pause_uses_cooperative_task_pause_without_affecting_siblings() {
    let t = common::TestRoot::new("goal-coop-task-pause");
    let root = tango_swarm::paths::SwarmRoot::at(&t.path);
    let srv = tango_swarm::lifecycle::RunningServer::start(
        tango_swarm::lifecycle::ServerOptions::new(
            root.clone(),
            tango_swarm::config::SwarmConfig::default(),
        ),
    )
    .unwrap();
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": "v1", "autonomy": "guarded", "budgetCny": 10}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let m1 = c
        .request(
            "member.add",
            json!({"swarmId": swarm_id, "role": "implementer", "name": "m1", "capabilities": ["code"]}),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let m2 = c
        .request(
            "member.add",
            json!({"swarmId": swarm_id, "role": "implementer", "name": "m2", "capabilities": ["code"]}),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let t1 = c
        .request(
            "task.create",
            json!({"swarmId": swarm_id, "title": "one", "requiredCapabilities": ["code"]}),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let t2 = c
        .request(
            "task.create",
            json!({"swarmId": swarm_id, "title": "two", "requiredCapabilities": ["code"]}),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let d1 = c.request("task.get", json!({"taskId": t1})).unwrap();
    let d2 = c.request("task.get", json!({"taskId": t2})).unwrap();
    // Either worker can receive the first task. Compare against the actual assignment.
    let (paused_task, paused_detail, sibling) = (t1.as_str(), &d1, t2.as_str());
    let sibling_member = d2["task"]["assigneeMemberId"].as_str().unwrap();
    assert!(sibling_member == m1 || sibling_member == m2);
    assert_ne!(d1["task"]["assigneeMemberId"], sibling_member);
    let lease_id = paused_detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = paused_detail["leases"][0]["fencingToken"].as_i64().unwrap();
    let writer = c
        .request(
            "worker.writerBegin",
            json!({
                "swarmId": swarm_id,
                "memberId": paused_detail["task"]["assigneeMemberId"],
                "taskId": paused_task,
                "leaseId": lease_id,
                "fencingToken": token,
            }),
        )
        .unwrap()["writerId"]
        .as_str()
        .unwrap()
        .to_string();
    let changed = c
        .request(
            "swarm.setGoal",
            json!({
                "swarmId": swarm_id,
                "goal": "v2 without one feature",
                "reason": "remove one",
                "changedBy": "user",
                "pauseTaskIds": [paused_task],
            }),
        )
        .unwrap();
    assert_eq!(changed["pausedForBudget"], false);
    let after = c.request("task.get", json!({"taskId": paused_task})).unwrap();
    assert_eq!(after["task"]["status"], "paused");
    assert_eq!(after["task"]["leaseId"], lease_id, "cooperative pause keeps lease until ack");
    let check = c
        .request("worker.writerCheck", json!({"writerId": writer}))
        .unwrap();
    assert_eq!(check["pauseRequested"], true, "{check}");
    let renewed = c
        .request(
            "lease.renew",
            json!({"leaseId": lease_id, "fencingToken": token, "ttlMs": 30_000}),
        )
        .unwrap();
    assert_eq!(renewed["pauseRequested"], true);
    let sibling_before = c.request("task.get", json!({"taskId": sibling})).unwrap();
    assert_eq!(sibling_before["task"]["status"], "assigned");
    assert_eq!(sibling_before["task"]["assigneeMemberId"], sibling_member);
    c.request(
        "lease.pauseAck",
        json!({"leaseId": lease_id, "fencingToken": token, "note": "safe stop"}),
    )
    .unwrap();
    let released = c.request("task.get", json!({"taskId": paused_task})).unwrap();
    assert_eq!(released["task"]["leaseId"], serde_json::Value::Null);
    assert_eq!(released["task"]["status"], "paused");
    c.request("worker.writerEnd", json!({"writerId": writer}))
        .unwrap();
    let sibling_after = c.request("task.get", json!({"taskId": sibling})).unwrap();
    assert_eq!(sibling_after["task"]["status"], "assigned");
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();
}
