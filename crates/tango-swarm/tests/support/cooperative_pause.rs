mod common;
use common::{wait_until, TestRoot};
use serde_json::{json, Value};
use std::time::Duration;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::protocol::ErrorCode;

fn kinds(c: &Client, swarm_id: &str) -> Vec<String> {
    c.request("audit.query", json!({ "swarmId": swarm_id, "limit": 500 }))
        .unwrap()["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect()
}

fn setup_swarm(c: &Client, goal: &str) -> (String, String, String, String, i64) {
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": goal,
                "autonomy": "guarded",
                "budgetCny": 20,
                "acceptance": [{"id": "a1", "text": "done"}],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let m1 = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "m1",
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
                "title": "long task",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(detail["task"]["assigneeMemberId"], m1);
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    (swarm_id, m1, task_id, lease_id, token)
}

#[test]
fn cooperative_pause_keeps_lease_until_ack_or_timeout_and_can_be_cancelled() {
    let t = TestRoot::new("coop-pause");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();

    // 1. Cooperative pause: pause_requested keeps the lease valid until acknowledgement.
    let (swarm_id, member, task_id, lease_id, token) = setup_swarm(&c, "cooperative pause");
    let member2 = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "m2",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let paused = c
        .request("swarm.pause", json!({ "swarmId": swarm_id, "graceMs": 2000 }))
        .unwrap();
    assert_eq!(paused["state"], "pause_requested");
    assert_eq!(paused["revokedLeases"], 0);
    assert!(paused["deadlineAtMs"].as_i64().unwrap() > 0);
    let still = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(still["swarm"]["state"], "pause_requested");
    assert_eq!(still["swarm"]["pauseDetail"]["requestedBy"], "unknown");
    assert_eq!(still["swarm"]["pauseDetail"]["reason"], "unspecified");
    assert_eq!(still["swarm"]["pauseDetail"]["pauseId"], paused["pauseId"]);
    let task_during = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(task_during["task"]["status"], "assigned");
    assert_eq!(task_during["task"]["leaseId"], lease_id);
    // New work and lease transfer are blocked while the old writer is still unconfirmed.
    let new_task = c
        .request(
            "task.create",
            json!({ "swarmId": swarm_id, "title": "blocked during pause request" }),
        )
        .unwrap_err();
    assert_eq!(new_task.code, ErrorCode::Conflict);
    let takeover = c
        .request(
            "task.takeover",
            json!({ "taskId": task_id, "toMemberId": member2, "authorizedBy": "user" }),
        )
        .unwrap_err();
    assert_eq!(takeover.code, ErrorCode::Conflict);

    // Existing holder can still reach a safe point: progress, deliverable, renewal, then ack.
    c.request(
        "task.progress",
        json!({
            "leaseId": lease_id,
            "fencingToken": token,
            "stage": "progress",
            "message": "saving checkpoint before pause"
        }),
    )
    .unwrap();
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_id,
            "leaseId": lease_id,
            "fencingToken": token,
            "kind": "patch",
            "summary": "checkpoint before pause",
            "evidence": {"checkpoint": true},
        }),
    )
    .unwrap();
    c.request(
        "lease.renew",
        json!({ "leaseId": lease_id, "fencingToken": token, "ttlMs": 5000 }),
    )
    .unwrap();
    let wrong_token = c
        .request(
            "lease.pauseAck",
            json!({ "leaseId": lease_id, "fencingToken": token + 100, "note": "bad" }),
        )
        .unwrap_err();
    assert_eq!(wrong_token.code, ErrorCode::Conflict);
    let ack = c
        .request(
            "lease.pauseAck",
            json!({ "leaseId": lease_id, "fencingToken": token, "note": "safe at function boundary" }),
        )
        .unwrap();
    assert_eq!(ack["acknowledged"], true);
    assert_eq!(ack["swarmState"], "paused");
    assert_eq!(ack["remainingActiveLeases"], 0);
    let paused_detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(paused_detail["task"]["status"], "paused");
    assert!(paused_detail["task"]["leaseId"].is_null());
    assert!(paused_detail["task"]["worktreePath"].is_null()); // branch/worktree metadata preserved as absent here
    let leases = paused_detail["leases"].as_array().unwrap();
    assert_eq!(leases[0]["status"], "released");
    let audit_kinds = kinds(&c, &swarm_id);
    for expected in [
        "swarm.pause_requested",
        "lease.pause_acknowledged",
        "task.paused",
        "swarm.paused",
    ] {
        assert!(audit_kinds.iter().any(|k| k == expected), "missing {expected}");
    }
    let paused_event = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "kind": "swarm.paused", "limit": 10 }),
        )
        .unwrap();
    assert_eq!(paused_event["events"][0]["payload"]["cooperative"], true);
    assert_eq!(paused_event["events"][0]["payload"]["timedOut"], false);
    assert_eq!(paused_event["events"][0]["payload"]["allAcknowledged"], true);
    // Old holder can no longer progress after pause finalized.
    let stale = c
        .request(
            "task.progress",
            json!({ "leaseId": lease_id, "fencingToken": token, "stage": "progress" }),
        )
        .unwrap_err();
    assert_eq!(stale.code, ErrorCode::Conflict);

    // 2. Cancel a pending cooperative pause request without revoking its lease.
    let (cancel_id, _m, cancel_task, cancel_lease, cancel_token) =
        setup_swarm(&c, "cancel pause request");
    let child = c
        .request(
            "swarm.create",
            json!({
                "goal": "child under cooperative pause",
                "autonomy": "guarded",
                "parentSwarmId": cancel_id,
                "autoTeam": false,
                "budgetCny": 2,
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let requested = c
        .request("swarm.pause", json!({ "swarmId": cancel_id, "graceMs": 3000 }))
        .unwrap();
    assert_eq!(requested["state"], "pause_requested");
    assert_eq!(requested["cascadedSwarmIds"], json!([child]));
    let child_state = c.request("swarm.get", json!({ "swarmId": child })).unwrap();
    // A descendant with no active leases/writers may finish its cooperative pause
    // before the parent's grace window is cancelled; both states must resume cleanly.
    assert_eq!(child_state["swarm"]["pauseDetail"]["pauseId"], requested["pauseId"]);
    assert_eq!(child_state["swarm"]["pauseDetail"]["cascadedFrom"], cancel_id);
    let child_now = child_state["swarm"]["state"].as_str().unwrap_or("");
    assert!(
        matches!(child_now, "pause_requested" | "paused"),
        "unexpected cascaded child state: {child_state}"
    );
    let renewed = c
        .request(
            "swarm.resume",
            json!({ "swarmId": cancel_id }),
        )
        .unwrap();
    assert_eq!(renewed["state"], "running");
    assert_eq!(renewed["cancelledPauseRequest"], true);
    assert_eq!(renewed["cascadedSwarmIds"], json!([child]));
    let child_state = c.request("swarm.get", json!({ "swarmId": child })).unwrap();
    assert_eq!(child_state["swarm"]["state"], "running");
    let cancel_task_detail = c.request("task.get", json!({ "taskId": cancel_task })).unwrap();
    assert_eq!(cancel_task_detail["task"]["leaseId"], cancel_lease);
    assert_eq!(cancel_task_detail["task"]["status"], "assigned");
    c.request(
        "task.progress",
        json!({
            "leaseId": cancel_lease,
            "fencingToken": cancel_token,
            "stage": "progress",
            "message": "continues after pause cancelled"
        }),
    )
    .unwrap();
    assert!(kinds(&c, &cancel_id).iter().any(|k| k == "swarm.pause_cancelled"));

    // 3. Grace timeout force-revokes the lease before marking the Swarm paused.
    let (timeout_id, _m, timeout_task, timeout_lease, timeout_token) =
        setup_swarm(&c, "pause timeout");
    let requested = c
        .request("swarm.pause", json!({ "swarmId": timeout_id, "graceMs": 120,
            "requestedBy":"task:watchdog", "source":"scheduled-task", "reason":"budget guard",
            "sessionId":"run-42", "pauseId":"not-trusted" }))
        .unwrap();
    assert_eq!(requested["state"], "pause_requested");
    assert!(wait_until(
        || c.request("swarm.get", json!({ "swarmId": timeout_id }))
            .map(|v| v["swarm"]["state"] == "paused")
            .unwrap_or(false),
        Duration::from_secs(5),
    ));
    let timeout_task_detail = c.request("task.get", json!({ "taskId": timeout_task })).unwrap();
    assert_eq!(timeout_task_detail["task"]["status"], "paused");
    assert!(timeout_task_detail["task"]["leaseId"].is_null());
    assert_eq!(timeout_task_detail["leases"][0]["leaseId"], timeout_lease);
    assert_eq!(timeout_task_detail["leases"][0]["status"], "revoked");
    let stale = c
        .request(
            "task.progress",
            json!({ "leaseId": timeout_lease, "fencingToken": timeout_token, "stage": "progress" }),
        )
        .unwrap_err();
    assert_eq!(stale.code, ErrorCode::Conflict);
    let timeout_kinds = kinds(&c, &timeout_id);
    assert!(timeout_kinds.iter().any(|k| k == "swarm.pause_timeout"));
    let timeout_event = c
        .request(
            "audit.query",
            json!({ "swarmId": timeout_id, "kind": "swarm.paused", "limit": 10 }),
        )
        .unwrap();
    assert_eq!(timeout_event["events"][0]["payload"]["timedOut"], true);
    assert_eq!(timeout_event["events"][0]["payload"]["revokedLeases"], 1);
    let detail = c.request("swarm.get", json!({"swarmId":timeout_id})).unwrap();
    let pause = &detail["swarm"]["pauseDetail"];
    assert_eq!(pause["requestedBy"], "task:watchdog");
    assert!(pause["pauseId"].is_string());
    assert_ne!(pause["pauseId"], "not-trusted");
    let audit = c.request("audit.query",json!({"swarmId":timeout_id,
        "kinds":["swarm.pause_requested","swarm.pause_timeout","swarm.paused"]})).unwrap();
    let rows = audit["events"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for row in rows {
        assert_eq!(row["actor"]["id"], "task:watchdog");
        assert_eq!(row["payload"]["source"], "scheduled-task");
        assert_eq!(row["payload"]["reason"], "budget guard");
        assert_eq!(row["payload"]["sessionId"], "run-42");
        assert_eq!(row["payload"]["pauseId"], pause["pauseId"]);
    }
    let _: Value = json!({"member": member});
}

#[test]
fn writer_registration_is_exclusive_and_blocks_pause_until_writer_end() {
    let t = TestRoot::new("writer-pause");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let (swarm_id, member, task_id, lease_id, token) = setup_swarm(&c, "writer pause");
    let member2 = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "m2",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();

    let bad_token = c
        .request(
            "worker.writerBegin",
            json!({
                "swarmId": swarm_id,
                "memberId": member,
                "taskId": task_id,
                "leaseId": lease_id,
                "fencingToken": token + 1,
            }),
        )
        .unwrap_err();
    assert_eq!(bad_token.code, ErrorCode::Conflict);
    let wrong_member = c
        .request(
            "worker.writerBegin",
            json!({
                "swarmId": swarm_id,
                "memberId": member2,
                "taskId": task_id,
                "leaseId": lease_id,
                "fencingToken": token,
            }),
        )
        .unwrap_err();
    assert_eq!(wrong_member.code, ErrorCode::Conflict);
    let missing_lease = c
        .request(
            "worker.writerBegin",
            json!({ "swarmId": swarm_id, "memberId": member, "taskId": task_id }),
        )
        .unwrap_err();
    assert_eq!(missing_lease.code, ErrorCode::InvalidRequest);

    let began = c
        .request(
            "worker.writerBegin",
            json!({
                "swarmId": swarm_id,
                "memberId": member,
                "taskId": task_id,
                "leaseId": lease_id,
                "fencingToken": token,
            }),
        )
        .unwrap();
    let writer_id = began["writerId"].as_str().unwrap().to_string();
    assert!(!writer_id.is_empty());
    let duplicate = c
        .request(
            "worker.writerBegin",
            json!({
                "swarmId": swarm_id,
                "memberId": member,
                "taskId": task_id,
                "leaseId": lease_id,
                "fencingToken": token,
            }),
        )
        .unwrap_err();
    assert_eq!(duplicate.code, ErrorCode::Conflict);
    assert_eq!(
        c.request("worker.writerCheck", json!({ "writerId": writer_id }))
            .unwrap()["active"],
        true
    );

    let paused = c
        .request("swarm.pause", json!({ "swarmId": swarm_id, "graceMs": 2000 }))
        .unwrap();
    assert_eq!(paused["state"], "pause_requested");
    assert_eq!(
        c.request("worker.writerCheck", json!({ "writerId": writer_id }))
            .unwrap()["active"],
        false,
        "pause_requested must deactivate writers"
    );
    let resume = c
        .request("swarm.resume", json!({ "swarmId": swarm_id }))
        .unwrap_err();
    assert_eq!(resume.code, ErrorCode::Conflict);

    c.request("worker.writerEnd", json!({ "writerId": writer_id }))
        .unwrap();
    let paused_swarm = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(paused_swarm["swarm"]["state"], "paused");
    let paused_task = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(paused_task["task"]["status"], "paused");
    assert!(paused_task["task"]["leaseId"].is_null());
    assert_eq!(paused_task["leases"][0]["status"], "released");
    let writer_kinds = kinds(&c, &swarm_id);
    assert!(writer_kinds.iter().any(|k| k == "lease.pause_acknowledged"));
    assert!(writer_kinds.iter().any(|k| k == "swarm.paused"));
    let after_end = c
        .request("worker.writerCheck", json!({ "writerId": writer_id }))
        .map(|v| v["active"].as_bool().unwrap_or(false))
        .unwrap_or(false);
    assert!(!after_end);
    let resumed = c
        .request("swarm.resume", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(resumed["state"], "running");
}

#[test]
fn writer_registration_blocks_takeover_and_redispatch_until_writer_end() {
    let t = TestRoot::new("writer-redispatch");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let (swarm_id, member, task_id, lease_id, token) = setup_swarm(&c, "writer takeover");
    let member2 = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "m2",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let writer_id = c
        .request(
            "worker.writerBegin",
            json!({
                "swarmId": swarm_id,
                "memberId": member,
                "taskId": task_id,
                "leaseId": lease_id,
                "fencingToken": token,
            }),
        )
        .unwrap()["writerId"]
        .as_str()
        .unwrap()
        .to_string();

    let takeover = c
        .request(
            "task.takeover",
            json!({ "taskId": task_id, "toMemberId": member2, "authorizedBy": "user" }),
        )
        .unwrap_err();
    assert_eq!(takeover.code, ErrorCode::Conflict);

    c.request(
        "task.release",
        json!({ "leaseId": lease_id, "fencingToken": token }),
    )
    .unwrap();
    let released = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_ne!(
        released["task"]["status"], "assigned",
        "task must not re-dispatch while its writer is registered"
    );
    assert!(released["task"]["leaseId"].is_null());
    assert_eq!(
        c.request("worker.writerCheck", json!({ "writerId": writer_id }))
            .unwrap()["active"],
        false
    );

    c.request("worker.writerEnd", json!({ "writerId": writer_id }))
        .unwrap();
    let redispatched = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(redispatched["task"]["status"], "assigned");
    assert!(redispatched["task"]["leaseId"].as_str().is_some());
    assert_ne!(redispatched["task"]["leaseId"], json!(lease_id));

    let takeover = c
        .request(
            "task.takeover",
            json!({ "taskId": task_id, "toMemberId": member2, "authorizedBy": "user" }),
        )
        .unwrap();
    assert_eq!(takeover["assigneeMemberId"], member2);
}

#[test]
fn writer_check_rejects_expiry_and_writer_end_clears_revoked_lease() {
    let t = TestRoot::new("writer-expiry");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let (swarm_id, member, task_id, lease_id, token) = setup_swarm(&c, "writer expiry");
    let writer_id = c
        .request(
            "worker.writerBegin",
            json!({
                "swarmId": swarm_id,
                "memberId": member,
                "taskId": task_id,
                "leaseId": lease_id,
                "fencingToken": token,
            }),
        )
        .unwrap()["writerId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "lease.renew",
        json!({ "leaseId": lease_id, "fencingToken": token, "ttlMs": 1 }),
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(
        c.request("worker.writerCheck", json!({ "writerId": writer_id }))
            .unwrap()["active"],
        false
    );
    c.request("worker.writerEnd", json!({ "writerId": writer_id }))
        .unwrap();

    let (swarm2, member2, task2, lease2, token2) = setup_swarm(&c, "writer revoked");
    let writer2 = c
        .request(
            "worker.writerBegin",
            json!({
                "swarmId": swarm2,
                "memberId": member2,
                "taskId": task2,
                "leaseId": lease2,
                "fencingToken": token2,
            }),
        )
        .unwrap()["writerId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request("swarm.cancel", json!({ "swarmId": swarm2 }))
        .unwrap();
    assert_eq!(
        c.request("worker.writerCheck", json!({ "writerId": writer2 }))
            .unwrap()["active"],
        false
    );
    c.request("worker.writerEnd", json!({ "writerId": writer2 }))
        .unwrap();
}

#[test]
fn review_writer_requires_valid_review_assignment() {
    let t = TestRoot::new("writer-review");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "review writer",
                "autonomy": "guarded",
                "budgetCny": 20,
                "acceptance": [{"id": "a1", "text": "done"}],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let m1 = c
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
    let m2 = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "reviewer",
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
                "title": "medium task",
                "risk": "medium",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_id,
            "leaseId": lease_id,
            "fencingToken": token,
            "kind": "patch",
            "summary": "done",
            "evidence": {"selfCheck": "ok"},
        }),
    )
    .unwrap();
    c.request(
        "task.complete",
        json!({ "leaseId": lease_id, "fencingToken": token }),
    )
    .unwrap();
    let review_detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(review_detail["task"]["status"], "review");
    let assignee = review_detail["task"]["assigneeMemberId"].as_str().unwrap().to_string();
    let other = if assignee == m1 { m2.clone() } else { m1.clone() };

    let own_review = c
        .request(
            "worker.writerBegin",
            json!({ "swarmId": swarm_id, "memberId": assignee, "taskId": task_id, "review": true }),
        )
        .unwrap_err();
    assert_eq!(own_review.code, ErrorCode::Conflict);
    let without_review = c
        .request(
            "worker.writerBegin",
            json!({ "swarmId": swarm_id, "memberId": other, "taskId": task_id }),
        )
        .unwrap_err();
    assert_eq!(without_review.code, ErrorCode::InvalidRequest);
    let review_with_lease = c
        .request(
            "worker.writerBegin",
            json!({
                "swarmId": swarm_id,
                "memberId": other,
                "taskId": task_id,
                "review": true,
                "leaseId": lease_id,
                "fencingToken": token,
            }),
        )
        .unwrap_err();
    assert_eq!(review_with_lease.code, ErrorCode::InvalidRequest);

    let writer_id = c
        .request(
            "worker.writerBegin",
            json!({ "swarmId": swarm_id, "memberId": other, "taskId": task_id, "review": true }),
        )
        .unwrap()["writerId"]
        .as_str()
        .unwrap()
        .to_string();
    let duplicate = c
        .request(
            "worker.writerBegin",
            json!({ "swarmId": swarm_id, "memberId": other, "taskId": task_id, "review": true }),
        )
        .unwrap_err();
    assert_eq!(duplicate.code, ErrorCode::Conflict);
    assert_eq!(
        c.request("worker.writerCheck", json!({ "writerId": writer_id }))
            .unwrap()["active"],
        true
    );
    c.request(
        "task.review",
        json!({
            "taskId": task_id,
            "reviewerMemberId": other,
            "approved": true,
            "evidence": {"ok": true},
        }),
    )
    .unwrap();
    assert_eq!(
        c.request("worker.writerCheck", json!({ "writerId": writer_id }))
            .unwrap()["active"],
        false
    );
    c.request("worker.writerEnd", json!({ "writerId": writer_id }))
        .unwrap();
}

#[test]
fn descendant_writer_blocks_parent_pause_finalization_and_resume() {
    let t = TestRoot::new("writer-descendant");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let parent = c
        .request(
            "swarm.create",
            json!({ "goal": "parent writer pause", "autonomy": "guarded", "budgetCny": 20 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let child = c
        .request(
            "swarm.create",
            json!({
                "goal": "child writer pause",
                "autonomy": "guarded",
                "parentSwarmId": parent,
                "autoTeam": false,
                "budgetCny": 2,
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member = c
        .request(
            "member.add",
            json!({ "swarmId": child, "role": "implementer", "name": "cw", "capabilities": ["code"] }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task = c
        .request(
            "task.create",
            json!({ "swarmId": child, "title": "child work", "requiredCapabilities": ["code"] }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({ "taskId": task })).unwrap();
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    let writer_id = c
        .request(
            "worker.writerBegin",
            json!({
                "swarmId": child,
                "memberId": member,
                "taskId": task,
                "leaseId": lease_id,
                "fencingToken": token,
            }),
        )
        .unwrap()["writerId"]
        .as_str()
        .unwrap()
        .to_string();
    let paused = c
        .request("swarm.pause", json!({ "swarmId": parent, "graceMs": 120 }))
        .unwrap();
    assert_eq!(paused["state"], "pause_requested");
    assert_eq!(paused["cascadedSwarmIds"], json!([child]));
    std::thread::sleep(Duration::from_millis(400));
    let parent_state = c.request("swarm.get", json!({ "swarmId": parent })).unwrap();
    assert_eq!(parent_state["swarm"]["state"], "pause_requested");
    let child_state = c.request("swarm.get", json!({ "swarmId": child })).unwrap();
    assert_eq!(child_state["swarm"]["state"], "pause_requested");
    let resume = c
        .request("swarm.resume", json!({ "swarmId": parent }))
        .unwrap_err();
    assert_eq!(resume.code, ErrorCode::Conflict);
    c.request("worker.writerEnd", json!({ "writerId": writer_id }))
        .unwrap();
    let parent_state = c.request("swarm.get", json!({ "swarmId": parent })).unwrap();
    assert_eq!(parent_state["swarm"]["state"], "paused");
    let child_state = c.request("swarm.get", json!({ "swarmId": child })).unwrap();
    assert_eq!(child_state["swarm"]["state"], "paused");
}
