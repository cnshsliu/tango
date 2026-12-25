mod common;
use common::TestRoot;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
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
