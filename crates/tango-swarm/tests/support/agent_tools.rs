mod common;
use common::TestRoot;
use serde_json::{json, Value};
use std::time::Duration;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::protocol::ErrorCode;

fn lease_for(c: &Client, task_id: &str) -> (String, i64) {
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["leaseId"] == lease_id.as_str())
        .unwrap()["fencingToken"]
        .as_i64()
        .unwrap();
    (lease_id, token)
}

#[test]
fn member_sessions_scope_agent_tools_and_audit_denials() {
    let t = TestRoot::new("agent-tools");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "agent tool delivery",
                "autonomy": "guarded",
                "budgetCny": 20,
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member_a = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "alpha",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let member_b = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "beta",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_a = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "alpha task",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let second = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "beta task",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let (lease_a, token_a) = lease_for(&c, &task_a);
    let (lease_b, token_b) = lease_for(&c, &second);

    // Sessions are bound to one member and the plaintext token is returned once.
    let session_a = c
        .request(
            "member.session.create",
            json!({ "swarmId": swarm_id, "memberId": member_a, "ttlMs": 60_000 }),
        )
        .unwrap();
    let token_session_a = session_a["token"].as_str().unwrap().to_string();
    assert!(token_session_a.starts_with("mst_"));
    assert_eq!(session_a["memberId"], member_a);
    let session_b = c
        .request(
            "member.session.create",
            json!({ "swarmId": swarm_id, "memberId": member_b, "ttlMs": 60_000 }),
        )
        .unwrap();
    let token_session_b = session_b["token"].as_str().unwrap().to_string();
    let listed = c
        .request("member.session.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let listed_text = listed.to_string();
    assert!(!listed_text.contains(&token_session_a));
    assert!(!listed_text.contains("token_hash"));
    assert_eq!(listed["sessions"].as_array().unwrap().len(), 2);
    assert!(listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["status"] == "active"));

    // Missing/invalid tokens are rejected and durably audited as agent.denied.
    let no_token = c
        .request(
            "agent.call",
            json!({
                "swarmId": swarm_id,
                "memberId": member_a,
                "action": "task_progress",
                "params": {"leaseId": lease_a, "fencingToken": token_a, "stage": "progress"},
            }),
        )
        .unwrap_err();
    assert_eq!(no_token.code, ErrorCode::Forbidden);
    // A token for member B cannot impersonate member A.
    let impersonate = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": token_session_b,
                "swarmId": swarm_id,
                "memberId": member_a,
                "action": "task_progress",
                "params": {"leaseId": lease_a, "fencingToken": token_a, "stage": "progress"},
            }),
        )
        .unwrap_err();
    assert_eq!(impersonate.code, ErrorCode::Forbidden);

    // Privileged actions are outside the agent tool surface.
    let grant = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": token_session_a,
                "swarmId": swarm_id,
                "memberId": member_a,
                "action": "member.grant",
                "params": {"capabilities": ["deploy-prod"]},
            }),
        )
        .unwrap_err();
    assert_eq!(grant.code, ErrorCode::Forbidden);
    let members = c
        .request("swarm.get", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(members["members"][0]["capabilities"], json!(["code"]));
    assert_eq!(members["members"][1]["capabilities"], json!(["code"]));

    // A valid session can progress/completion its own lease, propose and message with forced identity.
    let progress = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": token_session_a,
                "swarmId": swarm_id,
                "memberId": member_a,
                "action": "task_progress",
                "params": {
                    "leaseId": lease_a,
                    "fencingToken": token_a,
                    "stage": "progress",
                    "message": "agent working"
                },
            }),
        )
        .unwrap();
    assert_eq!(progress["allowed"], true);
    assert_eq!(progress["result"]["stage"], "progress");
    let proposal = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": token_session_a,
                "swarmId": swarm_id,
                "memberId": member_a,
                "action": "propose_task",
                "params": {
                    "proposerMemberId": member_b,
                    "payload": {"title": "document the API", "description": "write docs"},
                    "idempotencyKey": "agent-propose-1"
                },
            }),
        )
        .unwrap();
    let proposal_id = proposal["result"]["proposalId"].as_str().unwrap().to_string();
    let proposals = c
        .request("proposal.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let stored_proposal = proposals["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["proposalId"] == proposal_id.as_str())
        .unwrap();
    assert_eq!(stored_proposal["proposerMemberId"], member_a);
    assert_eq!(stored_proposal["kind"], "propose_task");

    let sent = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": token_session_a,
                "swarmId": swarm_id,
                "memberId": member_a,
                "action": "send_message",
                "params": {
                    "senderMemberId": member_b,
                    "intent": "notification",
                    "groupName": "team",
                    "payload": {"note": "agent update"}
                },
            }),
        )
        .unwrap();
    let message_id = sent["result"]["messageId"].as_str().unwrap().to_string();
    let messages = c
        .request("message.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let stored_message = messages["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["messageId"] == message_id.as_str())
        .unwrap();
    assert_eq!(stored_message["senderMemberId"], member_a);

    // A session cannot use another member's lease.
    let wrong_lease = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": token_session_a,
                "swarmId": swarm_id,
                "memberId": member_a,
                "action": "task_progress",
                "params": {"leaseId": lease_b, "fencingToken": token_b, "stage": "progress"},
            }),
        )
        .unwrap_err();
    assert_eq!(wrong_lease.code, ErrorCode::Forbidden);
    let b_after = c.request("task.get", json!({ "taskId": second })).unwrap();
    assert_eq!(b_after["task"]["status"], "assigned");

    // Deliverable + completion through the agent interface obey normal gates/events.
    let delivered = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": token_session_a,
                "swarmId": swarm_id,
                "memberId": member_a,
                "action": "deliverable_add",
                "params": {
                    "taskId": task_a,
                    "leaseId": lease_a,
                    "fencingToken": token_a,
                    "kind": "patch",
                    "summary": "agent patch",
                    "evidence": {"tests": "pass"}
                },
            }),
        )
        .unwrap();
    assert!(delivered["result"]["deliverableId"].as_str().unwrap().starts_with("d-"));
    let completed = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": token_session_a,
                "swarmId": swarm_id,
                "memberId": member_a,
                "action": "task_complete",
                "params": {"leaseId": lease_a, "fencingToken": token_a},
            }),
        )
        .unwrap();
    assert_eq!(completed["result"]["status"], "completed");

    // Revocation invalidates the token immediately and is audited.
    let session_a_id = session_a["sessionId"].as_str().unwrap().to_string();
    let revoked = c
        .request("member.session.revoke", json!({ "sessionId": session_a_id }))
        .unwrap();
    assert_eq!(revoked["changed"], true);
    let after_revoke = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": token_session_a,
                "swarmId": swarm_id,
                "memberId": member_a,
                "action": "send_message",
                "params": {"intent": "notification", "groupName": "team", "payload": {}},
            }),
        )
        .unwrap_err();
    assert_eq!(after_revoke.code, ErrorCode::Forbidden);

    // Expired sessions are rejected too.
    let short = c
        .request(
            "member.session.create",
            json!({ "swarmId": swarm_id, "memberId": member_b, "ttlMs": 1000 }),
        )
        .unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    let expired = c
        .request(
            "agent.call",
            json!({
                "memberSessionToken": short["token"],
                "swarmId": swarm_id,
                "memberId": member_b,
                "action": "send_message",
                "params": {"intent": "notification", "groupName": "team", "payload": {}},
            }),
        )
        .unwrap_err();
    assert_eq!(expired.code, ErrorCode::Forbidden);

    // All allowed calls and denied attempts are traceable without leaking session tokens.
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "kind": "agent.*", "limit": 200 }))
        .unwrap();
    let events = audit["events"].as_array().unwrap();
    let called = events.iter().filter(|e| e["kind"] == "agent.called").count();
    let denied = events.iter().filter(|e| e["kind"] == "agent.denied").count();
    assert_eq!(called, 5, "progress+proposal+message+deliverable+complete");
    assert!(denied >= 6, "missing token, impersonation, grant, wrong lease, revoked, expired");
    assert!(events
        .iter()
        .filter(|e| e["kind"] == "agent.denied")
        .all(|e| e["payload"]["allowed"] == false
            && e["payload"]["code"] == "FORBIDDEN"
            && e["payload"]["message"].is_string()));
    let audit_text = audit.to_string();
    assert!(!audit_text.contains(&token_session_a));
    assert!(!audit_text.contains(&token_session_b));
    let _: Value = json!({});
}
