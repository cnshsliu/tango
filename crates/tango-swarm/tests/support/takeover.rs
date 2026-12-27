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
fn task_takeover_transfers_lease_with_fencing_and_blocks_stale_writer() {
    let t = TestRoot::new("takeover");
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
                "goal": "takeover drill",
                "autonomy": "autonomous",
                "budgetCny": 30,
                "maxConcurrency": 2,
                "projectRoot": repo.display().to_string(),
                "baseRef": "main",
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let add_member = |name: &str, caps: Value| -> String {
        c.request(
            "member.add",
            json!({ "swarmId": swarm_id, "role": "implementer", "name": name, "capabilities": caps }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string()
    };
    let old_member = add_member("old-owner", json!(["code"]));
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "owned work",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let busy_member = add_member("busy-owner", json!(["code"]));
    let second_task = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "second work",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(second_task.starts_with("t-"));
    let busy_detail = c
        .request("task.get", json!({ "taskId": second_task }))
        .unwrap();
    assert_eq!(busy_detail["task"]["assigneeMemberId"], busy_member);
    let new_member = add_member("new-owner", json!(["code"]));
    let no_cap_member = add_member("no-code", json!(["review"]));
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let old_lease = detail["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["status"] == "active")
        .unwrap()["leaseId"]
        .as_str()
        .unwrap()
        .to_string();
    let old_token = detail["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["status"] == "active")
        .unwrap()["fencingToken"]
        .as_i64()
        .unwrap();
    assert_eq!(detail["task"]["assigneeMemberId"], old_member);
    let worktree = c
        .request("worktree.create", json!({ "taskId": task_id }))
        .unwrap();
    let worktree_path = root_path.join(worktree["worktreePath"].as_str().unwrap());
    c.request(
        "task.progress",
        json!({
            "leaseId": old_lease,
            "fencingToken": old_token,
            "stage": "started",
            "message": "old owner writing",
        }),
    )
    .unwrap();

    // Target member must exist, have the task capabilities, and not be busy elsewhere.
    let missing = c
        .request(
            "task.takeover",
            json!({ "taskId": task_id, "toMemberId": "m-missing" }),
        )
        .unwrap_err();
    assert_eq!(missing.code, tango_swarm::protocol::ErrorCode::NotFound);
    let lacking = c
        .request(
            "task.takeover",
            json!({ "taskId": task_id, "toMemberId": no_cap_member }),
        )
        .unwrap_err();
    assert_eq!(lacking.code, tango_swarm::protocol::ErrorCode::Conflict);
    let busy_target = c
        .request(
            "task.takeover",
            json!({ "taskId": task_id, "toMemberId": busy_member }),
        )
        .unwrap_err();
    assert_eq!(busy_target.code, tango_swarm::protocol::ErrorCode::Conflict);
    let same_member = c
        .request(
            "task.takeover",
            json!({ "taskId": task_id, "toMemberId": old_member }),
        )
        .unwrap_err();
    assert_eq!(same_member.code, tango_swarm::protocol::ErrorCode::Conflict);

    let taken = c
        .request(
            "task.takeover",
            json!({
                "taskId": task_id,
                "toMemberId": new_member,
                "authorizedBy": "local-user",
            }),
        )
        .unwrap();
    let new_lease = taken["leaseId"].as_str().unwrap().to_string();
    let new_token = taken["fencingToken"].as_i64().unwrap();
    assert_ne!(new_lease, old_lease);
    assert!(new_token > old_token);
    assert_eq!(taken["assigneeMemberId"], new_member);
    assert_eq!(taken["status"], "assigned");

    let after = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let leases = after["leases"].as_array().unwrap();
    let old_row = leases
        .iter()
        .find(|l| l["leaseId"] == old_lease.as_str())
        .unwrap();
    let new_row = leases
        .iter()
        .find(|l| l["leaseId"] == new_lease.as_str())
        .unwrap();
    assert_eq!(old_row["status"], "revoked");
    assert_eq!(new_row["status"], "active");
    assert!(new_row["fencingToken"].as_i64().unwrap() > old_row["fencingToken"].as_i64().unwrap());

    // Old worker loses write authority immediately; new member picks up the same assignment.
    for (method, params) in [
        (
            "task.progress",
            json!({
                "leaseId": old_lease,
                "fencingToken": old_token,
                "stage": "progress",
                "message": "stale writer",
            }),
        ),
        (
            "task.complete",
            json!({ "leaseId": old_lease, "fencingToken": old_token }),
        ),
    ] {
        let err = c.request(method, params).unwrap_err();
        assert_eq!(err.code, tango_swarm::protocol::ErrorCode::Conflict);
    }
    let assignment = c
        .request(
            "worker.assignment",
            json!({ "swarmId": swarm_id, "memberId": new_member }),
        )
        .unwrap();
    assert_eq!(assignment["assignment"]["taskId"], task_id);
    assert_eq!(assignment["assignment"]["leaseId"], new_lease);

    let old_member_view = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
    let member_status = |id: &str| -> String {
        old_member_view["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["memberId"] == id)
            .unwrap()["status"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(member_status(&old_member), "idle");
    assert_eq!(member_status(&new_member), "busy");

    // New owner completes the work after takeover; the old owner could not write it.
    std::fs::write(worktree_path.join("taken.txt"), "new owner\n").unwrap();
    git(&worktree_path, &["add", "taken.txt"]);
    git(&worktree_path, &["commit", "-m", "new owner delivery"]);
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_id,
            "leaseId": new_lease,
            "fencingToken": new_token,
            "kind": "commit",
            "summary": "delivered after takeover",
            "evidence": {"selfCheck": "ok"},
        }),
    )
    .unwrap();
    let completed = c
        .request(
            "task.complete",
            json!({ "leaseId": new_lease, "fencingToken": new_token }),
        )
        .unwrap();
    assert_eq!(completed["status"], "completed");

    let no_lease = c
        .request(
            "task.takeover",
            json!({ "taskId": task_id, "toMemberId": busy_member }),
        )
        .unwrap_err();
    assert_eq!(no_lease.code, tango_swarm::protocol::ErrorCode::Conflict);

    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 500 }))
        .unwrap();
    let events = audit["events"].as_array().unwrap();
    let kinds: Vec<String> = events
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    assert!(kinds.contains(&"task.takeover".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"lease.transferred".to_string()), "{kinds:?}");
    let transfer = events
        .iter()
        .find(|e| e["kind"] == "lease.transferred")
        .unwrap();
    assert_eq!(transfer["payload"]["fromLeaseId"], old_lease);
    assert_eq!(transfer["payload"]["toLeaseId"], new_lease);
    assert_eq!(transfer["payload"]["authorizedBy"], "local-user");

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
