mod common;
use common::TestRoot;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

#[test]
fn broker_injects_secret_into_allowed_host_without_exposing_it() {
    let secret_value = "sk-broker-secret-77aa99";
    std::env::set_var("TANGO_BROKER_TEST_KEY", secret_value);

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut raw = Vec::new();
        let mut buf = [0u8; 1024];
        let mut header_end = None;
        let mut content_length = 0usize;
        loop {
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if header_end.is_none() {
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(pos + 4);
                    let head = String::from_utf8_lossy(&raw[..pos]).to_string();
                    for line in head.lines() {
                        if let Some((name, value)) = line.split_once(':') {
                            if name.trim().eq_ignore_ascii_case("content-length") {
                                content_length = value.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
            }
            if let Some(end) = header_end {
                if raw.len() >= end + content_length {
                    break;
                }
            }
        }
        let text = String::from_utf8_lossy(&raw).to_string();
        assert!(
            text.contains(&format!("Authorization: Bearer {secret_value}")),
            "broker did not inject secret header: {text}"
        );
        assert!(text.starts_with("POST /api/ping HTTP/1.1"), "{text}");
        let body = r#"{"echo":"pong"}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).unwrap();
        stream.flush().unwrap();
    });

    let t = TestRoot::new("broker-proxy");
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "brokered call", "autonomy": "guarded", "budgetCny": 10 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let network_member = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "net-worker",
                "capabilities": ["code", "network"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let plain_member = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "reviewer",
                "name": "no-net",
                "capabilities": ["review"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "secret.register",
        json!({
            "name": "external-api",
            "source": "environment",
            "variable": "TANGO_BROKER_TEST_KEY",
            "swarmId": swarm_id,
            "allowedHosts": [format!("127.0.0.1:{port}")],
        }),
    )
    .unwrap();

    // A member without `network` capability cannot use the broker at all.
    let denied_member = c
        .request(
            "broker.request",
            json!({
                "secretName": "external-api",
                "url": format!("http://127.0.0.1:{port}/api/ping"),
                "swarmId": swarm_id,
                "memberId": plain_member,
            }),
        )
        .unwrap_err();
    assert_eq!(denied_member.code, tango_swarm::protocol::ErrorCode::Conflict);

    // Hosts not listed in allowedHosts are rejected before any network access.
    let denied_host = c
        .request(
            "broker.request",
            json!({
                "secretName": "external-api",
                "url": "http://127.0.0.2:9/escape",
                "swarmId": swarm_id,
                "memberId": network_member,
            }),
        )
        .unwrap_err();
    assert_eq!(denied_host.code, tango_swarm::protocol::ErrorCode::Conflict);

    let reply = c
        .request(
            "broker.request",
            json!({
                "secretName": "external-api",
                "url": format!("http://127.0.0.1:{port}/api/ping"),
                "method": "POST",
                "body": {"hello": "world"},
                "swarmId": swarm_id,
                "memberId": network_member,
            }),
        )
        .unwrap();
    assert_eq!(reply["status"], 200);
    assert_eq!(reply["body"], "{\"echo\":\"pong\"}");
    assert!(reply.to_string().find(secret_value).is_none());
    server.join().unwrap();

    let actions = c
        .request("action.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let action = &actions["actions"][0];
    assert_eq!(action["actionKind"], "broker.http");
    assert_eq!(action["state"], "succeeded");
    assert_eq!(action["risk"], "idempotent_write");
    assert!(actions.to_string().find(secret_value).is_none());
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 1000 }))
        .unwrap();
    assert!(audit.to_string().find(secret_value).is_none());
    let events: Vec<String> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    assert!(events.contains(&"broker.completed".to_string()), "{events:?}");
    assert!(events.contains(&"action.intended".to_string()));
    let db = std::fs::read(root.db_path()).unwrap();
    assert!(!db.windows(secret_value.len()).any(|w| w == secret_value.as_bytes()));

    let _: Value = reply;
    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
    std::env::remove_var("TANGO_BROKER_TEST_KEY");
}

#[test]
fn broker_rate_limit_retries_are_bounded_and_audited() {
    std::env::set_var("TANGO_BROKER_RETRY_KEY", "sk-retry-secret-11");

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let mut count = 0usize;
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf);
            count += 1;
            let response = if count < 3 {
                "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"wait\":1}  "
            } else {
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 13\r\nConnection: close\r\n\r\n{\"ok\":true}  "
            };
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
        count
    });

    let t = TestRoot::new("broker-retry");
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "retry brokered calls", "autonomy": "guarded", "budgetCny": 10 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "retry-worker",
                "capabilities": ["code", "network"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "secret.register",
        json!({
            "name": "retry-api",
            "source": "environment",
            "variable": "TANGO_BROKER_RETRY_KEY",
            "swarmId": swarm_id,
            "allowedHosts": [format!("127.0.0.1:{port}")],
        }),
    )
    .unwrap();
    let invalid = c
        .request(
            "broker.request",
            json!({
                "secretName": "retry-api",
                "url": format!("http://127.0.0.1:{port}/limited"),
                "swarmId": swarm_id,
                "memberId": member,
                "maxAttempts": 9,
            }),
        )
        .unwrap_err();
    assert_eq!(invalid.code, tango_swarm::protocol::ErrorCode::InvalidRequest);

    let reply = c
        .request(
            "broker.request",
            json!({
                "secretName": "retry-api",
                "url": format!("http://127.0.0.1:{port}/limited"),
                "swarmId": swarm_id,
                "memberId": member,
                "maxAttempts": 3,
            }),
        )
        .unwrap();
    assert_eq!(reply["status"], 200);
    assert_eq!(reply["attempts"], 3);
    assert!(reply["body"].as_str().unwrap().contains("\"ok\":true"));
    assert_eq!(server.join().unwrap(), 3);

    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 500 }))
        .unwrap();
    let events = audit["events"].as_array().unwrap();
    let limited = events
        .iter()
        .find(|e| e["kind"] == "broker.rate_limited")
        .expect("broker.rate_limited event");
    assert_eq!(limited["payload"]["attempts"], 3);
    assert_eq!(limited["payload"]["retriedStatuses"], json!([429, 429]));
    assert_eq!(limited["payload"]["finalStatus"], 200);
    let actions = c
        .request("action.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(actions["actions"][0]["result"]["attempts"], 3);
    assert!(audit.to_string().find("sk-retry-secret-11").is_none());

    // Exhausting a bounded budget returns the final 429 and stops after maxAttempts.
    let listener2 = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port2 = listener2.local_addr().unwrap().port();
    let server2 = std::thread::spawn(move || {
        let mut count = 0usize;
        for _ in 0..2 {
            let (mut stream, _) = listener2.accept().unwrap();
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf);
            count += 1;
            let response = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
            let _ = stream.write_all(response.as_bytes());
        }
        count
    });
    c.request(
        "secret.register",
        json!({
            "name": "retry-api-2",
            "source": "environment",
            "variable": "TANGO_BROKER_RETRY_KEY",
            "swarmId": swarm_id,
            "allowedHosts": [format!("127.0.0.1:{port2}")],
        }),
    )
    .unwrap();
    let exhausted = c
        .request(
            "broker.request",
            json!({
                "secretName": "retry-api-2",
                "url": format!("http://127.0.0.1:{port2}/limited"),
                "swarmId": swarm_id,
                "memberId": member,
                "maxAttempts": 2,
            }),
        )
        .unwrap();
    assert_eq!(exhausted["status"], 429);
    assert_eq!(exhausted["attempts"], 2);
    assert_eq!(server2.join().unwrap(), 2);
    let audit2 = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 500 }))
        .unwrap();
    assert!(audit2["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "broker.rate_limited"
            && e["payload"]["finalStatus"] == 429
            && e["payload"]["attempts"] == 2));

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
    std::env::remove_var("TANGO_BROKER_RETRY_KEY");
}

fn spawn_counting_http_server(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    count: Arc<AtomicUsize>,
    body: &'static str,
) -> std::thread::JoinHandle<()> {
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                        .unwrap();
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf);
                    count.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    })
}

#[test]
fn broker_request_is_denied_by_local_risk_policy() {
    let marker = "sk-policy-secret-42";
    std::env::set_var("TANGO_BROKER_POLICY_KEY", marker);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();

    let t = TestRoot::new("broker-policy");
    let root = SwarmRoot::at(&t.path);
    let mut cfg = SwarmConfig::default();
    cfg.risk_policy.forbidden_kinds = vec!["broker.".into()];
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "policy broker", "autonomy": "autonomous", "budgetCny": 10 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "policy-worker",
                "capabilities": ["code", "network"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "secret.register",
        json!({
            "name": "policy-api",
            "source": "environment",
            "variable": "TANGO_BROKER_POLICY_KEY",
            "swarmId": swarm_id,
            "allowedHosts": [format!("127.0.0.1:{port}")],
        }),
    )
    .unwrap();

    let denied = c
        .request(
            "broker.request",
            json!({
                "secretName": "policy-api",
                "url": format!("http://127.0.0.1:{port}/forbidden"),
                "swarmId": swarm_id,
                "memberId": member,
                "idempotencyKey": "policy-broker-1",
            }),
        )
        .unwrap_err();
    assert_eq!(denied.code, tango_swarm::protocol::ErrorCode::Conflict);
    assert_eq!(denied.details["denied"], true);
    assert_eq!(denied.details["policyRule"], "broker.");

    // No network connection was attempted before the policy denial.
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err());

    let actions = c
        .request("action.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(actions["actions"].as_array().unwrap().len(), 1);
    let action = &actions["actions"][0];
    assert_eq!(action["actionKind"], "broker.http");
    assert_eq!(action["state"], "denied");
    assert!(action["authorization"]
        .as_str()
        .unwrap()
        .contains("forbidden:broker."));
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 500 }))
        .unwrap();
    assert!(audit["events"].as_array().unwrap().iter().any(|event| {
        event["kind"] == "action.denied" && event["payload"]["rule"] == "broker."
    }));

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
    std::env::remove_var("TANGO_BROKER_POLICY_KEY");
}

#[test]
fn broker_request_requires_approval_and_is_idempotent() {
    let marker = "sk-approval-secret-93";
    std::env::set_var("TANGO_BROKER_APPROVAL_KEY", marker);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let count = Arc::new(AtomicUsize::new(0));
    let server = spawn_counting_http_server(
        listener,
        stop.clone(),
        count.clone(),
        r#"{"approved":true}"#,
    );

    let t = TestRoot::new("broker-approval");
    let root = SwarmRoot::at(&t.path);
    let mut cfg = SwarmConfig::default();
    cfg.risk_policy.require_approval_kinds = vec!["broker.http".into()];
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "approval broker", "autonomy": "autonomous", "budgetCny": 10 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "approval-worker",
                "capabilities": ["code", "network"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "secret.register",
        json!({
            "name": "approval-api",
            "source": "environment",
            "variable": "TANGO_BROKER_APPROVAL_KEY",
            "swarmId": swarm_id,
            "allowedHosts": [format!("127.0.0.1:{port}")],
        }),
    )
    .unwrap();
    let request = json!({
        "secretName": "approval-api",
        "url": format!("http://127.0.0.1:{port}/approved"),
        "method": "POST",
        "body": {"hello": "approval"},
        "swarmId": swarm_id,
        "memberId": member,
        "idempotencyKey": "broker-approved-1",
    });

    let pending = c.request("broker.request", request.clone()).unwrap_err();
    assert_eq!(pending.code, tango_swarm::protocol::ErrorCode::Conflict);
    assert_eq!(pending.details["requiresApproval"], true);
    let approval_id = pending.details["approvalId"]
        .as_str()
        .unwrap()
        .to_string();
    let action_id = pending.details["actionId"].as_str().unwrap().to_string();
    assert!(!approval_id.is_empty());
    assert_eq!(count.load(Ordering::SeqCst), 0);

    // Repeating the same request while the approval is pending stays gated and does not create
    // another approval or action row.
    let pending_again = c.request("broker.request", request.clone()).unwrap_err();
    assert_eq!(pending_again.code, tango_swarm::protocol::ErrorCode::Conflict);
    assert_eq!(pending_again.details["actionId"], action_id.as_str());
    let approvals = c
        .request("approval.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(approvals["approvals"].as_array().unwrap().len(), 1);
    assert_eq!(approvals["approvals"][0]["status"], "pending");
    assert_eq!(count.load(Ordering::SeqCst), 0);

    c.request(
        "approval.decide",
        json!({
            "approvalId": approval_id,
            "approved": true,
            "decidedBy": "local-user",
            "reason": "one-time brokered call",
        }),
    )
    .unwrap();

    let mut changed = request.clone();
    changed["body"] = json!({"hello": "different"});
    assert_eq!(c.request("broker.request", changed).unwrap_err().code, tango_swarm::protocol::ErrorCode::Conflict);
    let reply = c.request("broker.request", request.clone()).unwrap();
    assert_eq!(reply["actionId"], action_id.as_str());
    assert_eq!(reply["status"], 200);
    assert_eq!(reply["attempts"], 1);
    assert_eq!(count.load(Ordering::SeqCst), 1);

    // A replay with the same idempotency key returns the recorded outcome without another request.
    let duplicate = c.request("broker.request", request).unwrap();
    assert_eq!(duplicate["actionId"], action_id.as_str());
    assert_eq!(duplicate["duplicate"], true);
    assert_eq!(duplicate["status"], 200);
    assert_eq!(duplicate["attempts"], 1);
    assert_eq!(count.load(Ordering::SeqCst), 1);

    let actions = c
        .request("action.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(actions["actions"].as_array().unwrap().len(), 1);
    assert_eq!(actions["actions"][0]["state"], "succeeded");
    assert_eq!(actions["actions"][0]["authorization"], "approved");

    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
    std::env::remove_var("TANGO_BROKER_APPROVAL_KEY");
}

#[test]
fn broker_request_task_calls_require_active_lease() {
    let marker = "sk-lease-secret-55";
    std::env::set_var("TANGO_BROKER_LEASE_KEY", marker);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let count = Arc::new(AtomicUsize::new(0));
    let server = spawn_counting_http_server(
        listener,
        stop.clone(),
        count.clone(),
        r#"{"leased":true}"#,
    );

    let t = TestRoot::new("broker-lease");
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "lease broker", "autonomy": "guarded", "budgetCny": 10 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let lease_owner = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "lease-owner",
                "capabilities": ["code", "network"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let other_member = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "no-lease",
                "capabilities": ["network"],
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
                "title": "leased broker task",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let task = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(task["task"]["assigneeMemberId"], lease_owner.as_str());
    let lease = task["leases"][0].clone();
    let lease_id = lease["leaseId"].as_str().unwrap().to_string();
    let fencing_token = lease["fencingToken"].as_i64().unwrap();

    c.request(
        "secret.register",
        json!({
            "name": "lease-api",
            "source": "environment",
            "variable": "TANGO_BROKER_LEASE_KEY",
            "swarmId": swarm_id,
            "allowedHosts": [format!("127.0.0.1:{port}")],
        }),
    )
    .unwrap();

    // A member that does not hold the task lease cannot broker a task-scoped call.
    let wrong_member = c
        .request(
            "broker.request",
            json!({
                "secretName": "lease-api",
                "url": format!("http://127.0.0.1:{port}/leased"),
                "swarmId": swarm_id,
                "memberId": other_member,
                "taskId": task_id,
            }),
        )
        .unwrap_err();
    assert_eq!(
        wrong_member.code,
        tango_swarm::protocol::ErrorCode::Conflict
    );

    // A stale fencing token is rejected even for the lease owner.
    let stale = c
        .request(
            "broker.request",
            json!({
                "secretName": "lease-api",
                "url": format!("http://127.0.0.1:{port}/leased"),
                "swarmId": swarm_id,
                "memberId": lease_owner,
                "taskId": task_id,
                "leaseId": lease_id,
                "fencingToken": fencing_token + 10,
            }),
        )
        .unwrap_err();
    assert_eq!(stale.code, tango_swarm::protocol::ErrorCode::Conflict);
    assert_eq!(count.load(Ordering::SeqCst), 0);

    // The active lease owner can broker with an explicit fenced lease or an implicit task lease.
    let explicit = c
        .request(
            "broker.request",
            json!({
                "secretName": "lease-api",
                "url": format!("http://127.0.0.1:{port}/leased"),
                "swarmId": swarm_id,
                "memberId": lease_owner,
                "taskId": task_id,
                "leaseId": lease_id,
                "fencingToken": fencing_token,
            }),
        )
        .unwrap();
    assert_eq!(explicit["status"], 200);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let implicit = c
        .request(
            "broker.request",
            json!({
                "secretName": "lease-api",
                "url": format!("http://127.0.0.1:{port}/leased"),
                "swarmId": swarm_id,
                "memberId": lease_owner,
                "taskId": task_id,
            }),
        )
        .unwrap();
    assert_eq!(implicit["status"], 200);
    assert_eq!(count.load(Ordering::SeqCst), 2);

    let actions = c
        .request("action.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let broker_actions: Vec<&Value> = actions["actions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|action| action["actionKind"] == "broker.http")
        .collect();
    assert_eq!(broker_actions.len(), 2);
    for action in broker_actions {
        assert_eq!(action["state"], "succeeded");
        assert_eq!(action["taskId"], task_id.as_str());
    }

    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
    std::env::remove_var("TANGO_BROKER_LEASE_KEY");
}
