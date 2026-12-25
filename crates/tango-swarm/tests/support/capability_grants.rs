mod common;
use common::TestRoot;
use serde_json::json;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

#[test]
fn member_grants_are_auditable_and_revocation_fences_active_leases() {
    let t = TestRoot::new("capability-grants");
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "grant chain", "autonomy": "guarded", "budgetCny": 25 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let first = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "first",
                "capabilities": ["review"],
                "allowedDirs": ["docs"],
                "allowedTools": ["read_file"],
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
                "title": "needs code grant",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let waiting = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(waiting["task"]["status"], "ready");
    assert!(waiting["task"]["assigneeMemberId"].is_null());

    let initial = c
        .request("member.grants", json!({ "memberId": first }))
        .unwrap();
    assert_eq!(initial["capabilities"], json!(["review"]));
    assert_eq!(initial["allowedDirs"], json!(["docs"]));
    assert_eq!(initial["allowedTools"], json!(["read_file"]));
    assert_eq!(initial["history"].as_array().unwrap().len(), 0);

    // Additive grant is recorded and immediately unlocks dispatch.
    let granted = c
        .request(
            "member.grant",
            json!({
                "memberId": first,
                "capabilities": ["code"],
                "allowedDirs": ["worktree"],
                "allowedTools": ["shell"],
                "grantedBy": "local-user",
                "reason": "implementation approved",
            }),
        )
        .unwrap();
    assert_eq!(granted["changed"], true);
    assert_eq!(granted["capabilities"], json!(["review", "code"]));
    assert_eq!(granted["allowedDirs"], json!(["docs", "worktree"]));
    assert_eq!(granted["allowedTools"], json!(["read_file", "shell"]));
    let assigned = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(assigned["task"]["status"], "assigned");
    assert_eq!(assigned["task"]["assigneeMemberId"], first);
    let lease_id = assigned["leases"][0]["leaseId"].as_str().unwrap().to_string();
    let token = assigned["leases"][0]["fencingToken"].as_i64().unwrap();
    c.request(
        "task.progress",
        json!({
            "leaseId": lease_id,
            "fencingToken": token,
            "stage": "started",
            "message": "working under granted code capability",
        }),
    )
    .unwrap();

    // Idempotent grants do not create duplicate history or events.
    let again = c
        .request(
            "member.grant",
            json!({ "memberId": first, "capabilities": ["code"] }),
        )
        .unwrap();
    assert_eq!(again["changed"], false);
    let grants = c
        .request("member.grants", json!({ "memberId": first }))
        .unwrap();
    assert_eq!(grants["history"].as_array().unwrap().len(), 1);
    let history_entry = &grants["history"][0]["payload"];
    assert_eq!(history_entry["action"], "grant");
    assert_eq!(history_entry["addedCapabilities"], json!(["code"]));
    assert_eq!(history_entry["grantedBy"], "local-user");
    assert_eq!(history_entry["reason"], "implementation approved");

    // Revoking a required capability fences the active lease and returns work to dispatch.
    let revoked = c
        .request(
            "member.revoke",
            json!({
                "memberId": first,
                "capabilities": ["code"],
                "allowedDirs": ["docs"],
                "allowedTools": ["read_file"],
                "grantedBy": "local-user",
                "reason": "scope reduced",
            }),
        )
        .unwrap();
    assert_eq!(revoked["changed"], true);
    assert_eq!(revoked["capabilities"], json!(["review"]));
    assert_eq!(revoked["allowedDirs"], json!(["worktree"]));
    assert_eq!(revoked["allowedTools"], json!(["shell"]));
    assert_eq!(revoked["releasedTasks"].as_array().unwrap().len(), 1);
    assert_eq!(revoked["releasedTasks"][0]["taskId"], task_id);
    let after = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(after["task"]["status"], "ready");
    assert!(after["task"]["assigneeMemberId"].is_null());
    assert!(after["leases"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["leaseId"] == lease_id.as_str() && l["status"] == "revoked"));
    let stale = c
        .request(
            "task.progress",
            json!({
                "leaseId": lease_id,
                "fencingToken": token,
                "stage": "progress",
                "message": "stale after revocation",
            }),
        )
        .unwrap_err();
    assert_eq!(stale.code, tango_swarm::protocol::ErrorCode::Conflict);
    let grants = c
        .request("member.grants", json!({ "memberId": first }))
        .unwrap();
    assert_eq!(grants["history"].as_array().unwrap().len(), 2);
    assert_eq!(grants["history"][0]["payload"]["action"], "revoke");
    assert_eq!(
        grants["history"][0]["payload"]["removedCapabilities"],
        json!(["code"])
    );

    // Another member can be granted the capability; dispatch picks the newly capable member.
    let second = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "second",
                "capabilities": [],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "member.grant",
        json!({
            "memberId": second,
            "capabilities": ["code"],
            "grantedBy": "local-user",
            "reason": "backup implementer",
        }),
    )
    .unwrap();
    let reassigned = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(reassigned["task"]["status"], "assigned");
    assert_eq!(reassigned["task"]["assigneeMemberId"], second);

    // Revocations must reference held grants; malformed requests fail clearly.
    let missing_grant = c
        .request(
            "member.revoke",
            json!({ "memberId": first, "capabilities": ["code"] }),
        )
        .unwrap_err();
    assert_eq!(missing_grant.code, tango_swarm::protocol::ErrorCode::Conflict);
    let missing_dir = c
        .request(
            "member.revoke",
            json!({ "memberId": first, "allowedDirs": ["never-granted"] }),
        )
        .unwrap_err();
    assert_eq!(missing_dir.code, tango_swarm::protocol::ErrorCode::Conflict);
    let empty = c
        .request("member.grant", json!({ "memberId": first }))
        .unwrap_err();
    assert_eq!(empty.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    let bad_type = c
        .request(
            "member.grant",
            json!({ "memberId": first, "capabilities": "code" }),
        )
        .unwrap_err();
    assert_eq!(bad_type.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    let unknown_member = c
        .request(
            "member.grant",
            json!({ "memberId": "m-missing", "capabilities": ["code"] }),
        )
        .unwrap_err();
    assert_eq!(unknown_member.code, tango_swarm::protocol::ErrorCode::NotFound);

    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 500 }))
        .unwrap();
    let kinds: Vec<String> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    assert!(kinds.contains(&"member.grants_changed".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"task.capability_revoked".to_string()), "{kinds:?}");

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
