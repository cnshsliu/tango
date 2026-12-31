mod common;
use common::{wait_until, TestRoot};
use serde_json::json;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

#[test]
fn owner_mail_is_scoped_durable_and_not_a_worker() {
    let t = TestRoot::new("owner-mail");
    let root = SwarmRoot::at(&t.path);
    let start = || RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let srv = start();
    let c = Client::connect_local(&root).unwrap();
    let create = || c.request("swarm.create", json!({"goal":"mail"})).unwrap()["swarmId"].clone();
    let sid = create();
    let other = create();
    let scope = json!({"swarmId":sid});
    let detail = c.request("swarm.get", scope.clone()).unwrap();
    let owner = &detail["owner"]["memberId"];
    assert_eq!(detail["owner"]["kind"], "human");
    assert_eq!(detail["members"], json!([]));
    assert!(c.request("member.session.create", json!({"swarmId":sid,"memberId":owner})).is_err());
    let member = c.request("member.add", json!({"swarmId":sid,"role":"implementer","name":"worker"})).unwrap()["memberId"].clone();
    let mail = json!({"swarmId":sid,"recipientMemberId":member,"kind":"chat","text":"private","idempotencyKey":"once"});
    let sent = c.request("message.direct", mail.clone()).unwrap();
    let mut bad = mail.clone();
    bad["swarmId"] = other;
    assert!(c.request("message.direct", bad).is_err());
    for method in ["message.deliver", "message.ack"] {
        assert!(c.request(method, json!({"memberId":member,"messageId":sent["messageId"],"status":"processed"})).is_err());
    }
    c.request("runtime.shutdown", json!({"graceMs":200})).unwrap();
    srv.wait().unwrap();
    let srv = start();
    let c = Client::connect_local(&root).unwrap();
    let retry = c.request("message.direct", mail).unwrap();
    assert_eq!(retry["messageId"], sent["messageId"]);
    assert_eq!(retry["duplicate"], true);
    let rows = c.request("message.list", scope).unwrap();
    assert_eq!(rows["messages"].as_array().unwrap().len(), 1);
    assert_eq!(rows["messages"][0]["senderMemberId"], *owner);
    assert_eq!(rows["messages"][0]["status"], "queued");
    c.request("runtime.shutdown", json!({"graceMs":200})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn discussion_freezes_audience_and_versions_owner_decisions() {
    let t = TestRoot::new("discussion");
    let root = SwarmRoot::at(&t.path);
    let start = || RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let srv = start();
    let c = Client::connect_local(&root).unwrap();
    let sid = c.request("swarm.create", json!({"goal":"discuss"})).unwrap()["swarmId"].clone();
    let member = |name| c.request("member.add",json!({"swarmId":sid,"role":"implementer","name":name})).unwrap()["memberId"].clone();
    let a = member("a");
    let b = member("b");
    let task = c.request("task.create",json!({"swarmId":sid,"title":"topic"})).unwrap()["taskId"].clone();
    let post = |p| c.request("message.discuss",p);
    let meeting = json!({"swarmId":sid,"taskId":task,"goalVersion":1,"kind":"meeting","memberIds":[a,b],"text":"why?","idempotencyKey":"ask"});
    for (field, value) in [("memberIds",json!([a,a])),("memberIds",json!([a,"foreign"])),("taskId",json!("bad")),("goalVersion",json!(2)),("actor",json!("owner"))] {
        let mut bad = meeting.clone();
        bad[field] = value;
        assert!(post(bad).is_err());
    }
    let first = post(meeting.clone()).unwrap();
    assert_eq!(first["version"],1);
    member("late");
    let broadcast = post(json!({"swarmId":sid,"goalVersion":1,"kind":"broadcast","text":"hello","idempotencyKey":"all"})).unwrap();
    assert_eq!(broadcast["recipientCount"],3);
    let gated = c.request("action.begin", json!({
        "swarmId":sid, "actor":a, "actionKind":"deploy", "risk":"high_risk",
        "idempotencyKey":"deploy-1", "targetService":"test"
    })).unwrap();
    assert_eq!(gated["requiresApproval"], true);
    let mut decision = json!({"swarmId":sid,"goalVersion":1,"kind":"decision","threadId":first["threadId"],"expectedVersion":1,"text":"ship","idempotencyKey":"decide"});
    assert_eq!(post(decision.clone()).unwrap()["recipientCount"],2);
    // A decision sent to every participant is not an approval.
    let pending = c.request("approval.list", json!({"swarmId":sid})).unwrap();
    assert!(pending["approvals"].as_array().unwrap().iter().any(|row|
        row["approvalId"] == gated["approvalId"] && row["status"] == "pending"));
    let dispatch = json!({"actionId":gated["actionId"],"state":"dispatched"});
    assert_eq!(
        c.request("action.update", dispatch).unwrap_err().code,
        tango_swarm::protocol::ErrorCode::Conflict
    );
    decision["text"] = json!("hold");
    assert!(post(decision.clone()).is_err());
    decision["idempotencyKey"] = json!("revise");
    assert!(post(decision.clone()).is_err());
    decision["expectedVersion"] = json!(2);
    decision["ownerMemberId"] = a.clone();
    decision["conditions"] = json!(["run smoke tests before merge", "report residual risks"]);
    let decided = post(decision.clone()).unwrap();
    assert_eq!(decided["version"],3);
    assert_eq!(decided["decisionOwnerMemberId"], a);
    assert_eq!(decided["conditions"].as_array().unwrap().len(), 2);
    let mut bad_owner = decision.clone();
    bad_owner["idempotencyKey"] = json!("bad-owner");
    bad_owner["expectedVersion"] = json!(3);
    bad_owner["ownerMemberId"] = json!("foreign");
    assert!(post(bad_owner).is_err());
    c.request("runtime.shutdown",json!({"graceMs":200})).unwrap();
    srv.wait().unwrap();
    let srv = start();
    let c = Client::connect_local(&root).unwrap();
    assert_eq!(c.request("message.discuss",meeting).unwrap()["duplicate"],true);
    let rows = c.request("message.list",json!({"swarmId":sid,"taskId":task})).unwrap();
    let rows = rows["messages"].as_array().unwrap();
    assert_eq!(rows.len(),6);
    assert!(rows.iter().all(|m| m["receipt"]=="queued" && m["payload"]["threadId"]==first["threadId"]));
    c.request("runtime.shutdown",json!({"graceMs":200})).unwrap();
    srv.wait().unwrap();
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn structured_messages_track_delivery_decisions_correlation_and_expiry() {
    let t = TestRoot::new("messaging");
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request("swarm.create", json!({ "goal": "message protocol" }))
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
    let sender = add_member("sender");
    let recipient = add_member("recipient");
    let offline = add_member("offline");

    // Recipient must belong to the Swarm; unknown destinations are rejected at send time.
    let bad_recipient = c
        .request(
            "message.send",
            json!({
                "swarmId": swarm_id,
                "senderMemberId": sender,
                "recipientMemberId": "m-missing",
                "intent": "request",
                "payload": {"question": "which API?"},
            }),
        )
        .unwrap_err();
    assert_eq!(bad_recipient.code, tango_swarm::protocol::ErrorCode::NotFound);

    let sent = c
        .request(
            "message.send",
            json!({
                "swarmId": swarm_id,
                "senderMemberId": sender,
                "recipientMemberId": recipient,
                "intent": "request",
                "correlationId": "decision-api",
                "idempotencyKey": "ask-api-v1",
                "priority": 5,
                "payload": {"question": "which API?", "contract": {"path": "/v1/items"}},
            }),
        )
        .unwrap();
    let request_id = sent["messageId"].as_str().unwrap().to_string();
    assert_eq!(sent["duplicate"], false);
    let duplicate = c
        .request(
            "message.send",
            json!({
                "swarmId": swarm_id,
                "senderMemberId": sender,
                "recipientMemberId": recipient,
                "intent": "request",
                "idempotencyKey": "ask-api-v1",
                "payload": {"question": "different but same key"},
            }),
        )
        .unwrap();
    assert_eq!(duplicate["messageId"], request_id);
    assert_eq!(duplicate["duplicate"], true);

    // Only the addressed member can receive it; duplicate delivery is idempotent.
    let wrong = c
        .request(
            "message.deliver",
            json!({ "messageId": request_id, "memberId": sender }),
        )
        .unwrap_err();
    assert_eq!(wrong.code, tango_swarm::protocol::ErrorCode::Conflict);
    let delivered = c
        .request(
            "message.deliver",
            json!({ "messageId": request_id, "memberId": recipient }),
        )
        .unwrap();
    assert_eq!(delivered["status"], "delivered");
    assert_eq!(delivered["duplicate"], false);
    let redelivered = c
        .request(
            "message.deliver",
            json!({ "messageId": request_id, "memberId": recipient }),
        )
        .unwrap();
    assert_eq!(redelivered["status"], "delivered");
    assert_eq!(redelivered["duplicate"], true);

    // Acknowledgement distinguishes processed vs rejected and is terminal/idempotent.
    let ack_before_delivery = c.request(
        "message.send",
        json!({
            "swarmId": swarm_id,
            "senderMemberId": sender,
            "recipientMemberId": recipient,
            "intent": "notification",
            "payload": {"note": "queued only"},
        }),
    );
    let queued_id = ack_before_delivery.unwrap()["messageId"]
        .as_str()
        .unwrap()
        .to_string();
    let premature = c
        .request(
            "message.ack",
            json!({ "messageId": queued_id, "memberId": recipient, "status": "processed" }),
        )
        .unwrap_err();
    assert_eq!(premature.code, tango_swarm::protocol::ErrorCode::Conflict);

    let processed = c
        .request(
            "message.ack",
            json!({
                "messageId": request_id,
                "memberId": recipient,
                "status": "processed",
                "reason": "implemented contract",
            }),
        )
        .unwrap();
    assert_eq!(processed["status"], "processed");
    assert_eq!(processed["duplicate"], false);
    let processed_again = c
        .request(
            "message.ack",
            json!({ "messageId": request_id, "memberId": recipient, "status": "processed" }),
        )
        .unwrap();
    assert_eq!(processed_again["duplicate"], true);
    let conflicting = c
        .request(
            "message.ack",
            json!({ "messageId": request_id, "memberId": recipient, "status": "rejected" }),
        )
        .unwrap_err();
    assert_eq!(conflicting.code, tango_swarm::protocol::ErrorCode::Conflict);

    // A correlated reply links back to the original request id.
    let reply = c
        .request(
            "message.send",
            json!({
                "swarmId": swarm_id,
                "senderMemberId": recipient,
                "recipientMemberId": sender,
                "intent": "reply",
                "correlationId": "decision-api",
                "payload": {"decision": "POST /v1/items", "refMessageId": request_id},
            }),
        )
        .unwrap();
    let reply_id = reply["messageId"].as_str().unwrap().to_string();
    let chain = c
        .request(
            "message.list",
            json!({ "swarmId": swarm_id, "correlationId": "decision-api" }),
        )
        .unwrap();
    let chain_messages = chain["messages"].as_array().unwrap();
    assert_eq!(chain_messages.len(), 2);
    assert_eq!(chain_messages[0]["messageId"], request_id);
    assert_eq!(chain_messages[1]["messageId"], reply_id);
    assert_eq!(chain_messages[1]["intent"], "reply");
    assert_eq!(chain_messages[1]["payload"]["refMessageId"], request_id);

    // Rejected decision path.
    let reject_sent = c
        .request(
            "message.send",
            json!({
                "swarmId": swarm_id,
                "senderMemberId": sender,
                "recipientMemberId": recipient,
                "intent": "proposal",
                "payload": {"change": "schema"},
            }),
        )
        .unwrap()["messageId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "message.deliver",
        json!({ "messageId": reject_sent, "memberId": recipient }),
    )
    .unwrap();
    let rejected = c
        .request(
            "message.ack",
            json!({
                "messageId": reject_sent,
                "memberId": recipient,
                "status": "rejected",
                "reason": "breaking change",
            }),
        )
        .unwrap();
    assert_eq!(rejected["status"], "rejected");

    // Offline recipient: persisted message expires via maintenance sweep and cannot be delivered.
    let expired_id = c
        .request(
            "message.send",
            json!({
                "swarmId": swarm_id,
                "senderMemberId": sender,
                "recipientMemberId": offline,
                "intent": "notification",
                "expiresAtMs": now_ms() - 1000,
                "payload": {"note": "should expire while offline"},
            }),
        )
        .unwrap()["messageId"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        wait_until(
            || {
                c.request(
                    "message.list",
                    json!({ "swarmId": swarm_id, "status": "expired" }),
                )
                .map(|v| {
                    v["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|m| m["messageId"] == expired_id.as_str())
                })
                .unwrap_or(false)
            },
            Duration::from_secs(5)
        ),
        "offline message was not expired by the maintenance sweep"
    );
    let late_delivery = c
        .request(
            "message.deliver",
            json!({ "messageId": expired_id, "memberId": offline }),
        )
        .unwrap();
    assert_eq!(late_delivery["status"], "expired");
    assert_eq!(late_delivery["expired"], true);
    let late_ack = c
        .request(
            "message.ack",
            json!({ "messageId": expired_id, "memberId": offline, "status": "processed" }),
        )
        .unwrap_err();
    assert_eq!(late_ack.code, tango_swarm::protocol::ErrorCode::Conflict);

    // User/system revocation expires a queued or delivered message; decided messages cannot expire.
    let revoke_id = c
        .request(
            "message.send",
            json!({
                "swarmId": swarm_id,
                "senderMemberId": sender,
                "recipientMemberId": offline,
                "intent": "request",
                "payload": {"note": "revoke me"},
            }),
        )
        .unwrap()["messageId"]
        .as_str()
        .unwrap()
        .to_string();
    let revoked = c
        .request("message.expire", json!({ "messageId": revoke_id, "reason": "superseded" }))
        .unwrap();
    assert_eq!(revoked["status"], "expired");
    let revoked_again = c
        .request("message.expire", json!({ "messageId": revoke_id }))
        .unwrap();
    assert_eq!(revoked_again["duplicate"], true);
    let revoke_terminal = c
        .request("message.expire", json!({ "messageId": request_id }))
        .unwrap_err();
    assert_eq!(revoke_terminal.code, tango_swarm::protocol::ErrorCode::Conflict);

    // Filtered listing exposes queued/delivered/processed/rejected/expired states.
    let all = c
        .request("message.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let statuses: Vec<String> = all["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["status"].as_str().unwrap().to_string())
        .collect();
    for expected in ["processed", "rejected", "expired", "queued"] {
        assert!(statuses.contains(&expected.to_string()), "{statuses:?}");
    }
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 500 }))
        .unwrap();
    let kinds: Vec<String> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    for expected in [
        "message.sent",
        "message.delivered",
        "message.processed",
        "message.rejected",
        "message.expired",
    ] {
        assert!(kinds.contains(&expected.to_string()), "missing {expected}: {kinds:?}");
    }
    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
