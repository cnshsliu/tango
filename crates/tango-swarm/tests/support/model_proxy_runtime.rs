mod common;
use common::{TestRoot};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tango_swarm::client::Client;
use tango_swarm::config::{ModelProxyConfig, RiskPolicy, SwarmConfig};
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::protocol::ErrorCode;

fn read_request(stream: &mut TcpStream) -> String {
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut raw = Vec::new();
    let mut buf = [0u8; 1024];
    let mut end = None;
    let mut len = 0usize;
    loop {
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 { break; }
        raw.extend_from_slice(&buf[..n]);
        if end.is_none() {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                end = Some(pos + 4);
                let head = String::from_utf8_lossy(&raw[..pos]).to_string();
                for line in head.lines() {
                    if let Some((name, value)) = line.split_once(':') {
                        if name.trim().eq_ignore_ascii_case("content-length") {
                            len = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
            }
        }
        if let Some(pos) = end {
            if raw.len() >= pos + len { break; }
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
}

struct Fixture {
    client: Client,
    swarm_id: String,
    member_id: String,
    task_id: String,
    lease_id: String,
    token: i64,
    session_token: String,
}

fn setup(cfg: SwarmConfig, tag: &str) -> (TestRoot, RunningServer, Fixture) {
    let t = TestRoot::new(tag);
    let root = SwarmRoot::at(t.path.join("runtime"));
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c.request("swarm.create", json!({"goal":"model proxy","autonomy":"autonomous","budgetCny":20}))
        .unwrap()["swarmId"].as_str().unwrap().to_string();
    let member_id = c.request("member.add", json!({"swarmId":swarm_id,"role":"implementer","name":"coder","capabilities":["code"]}))
        .unwrap()["memberId"].as_str().unwrap().to_string();
    let task_id = c.request("task.create", json!({"swarmId":swarm_id,"title":"model task","requiredCapabilities":["code"]}))
        .unwrap()["taskId"].as_str().unwrap().to_string();
    let detail = c.request("task.get", json!({"taskId":task_id})).unwrap();
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    let session_token = c.request("member.session.create", json!({"swarmId":swarm_id,"memberId":member_id,"ttlMs":60000}))
        .unwrap()["token"].as_str().unwrap().to_string();
    let _ = &root;
    (t, srv, Fixture { client: c, swarm_id, member_id, task_id, lease_id, token, session_token })
}

fn register_secret(c: &Client, fx: &Fixture, port: u16, var: &str) {
    c.request("secret.register", json!({
        "name":"provider-key","source":"environment","variable":var,"swarmId":fx.swarm_id,
        "allowedHosts":[format!("127.0.0.1:{port}")],"injectHeader":"Authorization","injectFormat":"Bearer {value}"
    })).unwrap();
}

fn model_params(fx: &Fixture, body: Value) -> Value {
    json!({
        "swarmId": fx.swarm_id, "memberId": fx.member_id, "taskId": fx.task_id,
        "leaseId": fx.lease_id, "fencingToken": fx.token,
        "memberSessionToken": fx.session_token, "body": body
    })
}

#[test]
fn model_request_authorizes_injects_secret_and_audits_metadata_only() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured = Arc::new(Mutex::new(String::new()));
    let cap = captured.clone();
    let provider = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let raw = read_request(&mut stream);
        *cap.lock().unwrap() = raw;
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"hello-proxy\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n"
        );
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse.len(), sse).unwrap();
        stream.flush().unwrap();
    });
    let var = format!("TANGO_TEST_MODEL_KEY_{}", std::process::id());
    std::env::set_var(&var, "upstream-secret-xyz");
    let cfg = SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            ..ModelProxyConfig::default()
        }),
        ..SwarmConfig::default()
    };
    let (_t, srv, fx) = setup(cfg, "model-proxy-ok");
    register_secret(&fx.client, &fx, port, &var);
    let prompt = "private-prompt-leaf-secret";
    let result = fx.client.request("model.request", model_params(&fx, json!({
        "model":"swarm/runtime","stream":true,"messages":[{"role":"user","content":prompt}]
    }))).unwrap();
    assert_eq!(result["status"], 200);
    let body = result["body"].as_str().unwrap();
    assert!(body.contains("hello-proxy"), "{body}");
    provider.join().unwrap();
    let raw = captured.lock().unwrap().clone();
    assert!(raw.contains("Authorization: Bearer upstream-secret-xyz") || raw.contains("authorization: Bearer upstream-secret-xyz"), "{raw}");
    assert!(raw.contains("\"model\":\"provider-model\""), "{raw}");
    assert!(!result.to_string().contains("upstream-secret-xyz"));
    let actions = fx.client.request("action.list", json!({"swarmId":fx.swarm_id})).unwrap();
    let action = &actions["actions"][0];
    assert_eq!(action["actionKind"], "model.request");
    assert_eq!(action["state"], "succeeded");
    assert_eq!(action["result"]["status"], 200);
    assert!(action["result"].get("body").is_none());
    let actions_text = actions.to_string();
    assert!(!actions_text.contains("upstream-secret-xyz"));
    assert!(!actions_text.contains(prompt));
    let events = fx.client.request("audit.query", json!({"swarmId":fx.swarm_id,"limit":500})).unwrap();
    let events_text = events.to_string();
    for kind in ["model.request_dispatched", "model.request_completed"] {
        assert!(events["events"].as_array().unwrap().iter().any(|e| e["kind"] == kind), "missing {kind}: {events_text}");
    }
    assert!(!events_text.contains("upstream-secret-xyz"));
    assert!(!events_text.contains(prompt));
    let _ = fx.client.request("runtime.shutdown", json!({"graceMs": 200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}

#[test]
fn model_request_rejects_identity_session_and_host_mismatch_before_upstream() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let var = format!("TANGO_TEST_MODEL_KEY_NEG_{}", std::process::id());
    std::env::set_var(&var, "upstream-secret-neg");
    let cfg = SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            ..ModelProxyConfig::default()
        }),
        risk_policy: RiskPolicy { forbidden_kinds: vec!["model.request".into()], require_approval_kinds: vec![] },
        ..SwarmConfig::default()
    };
    let (_t, srv, fx) = setup(cfg, "model-proxy-deny");
    register_secret(&fx.client, &fx, port, &var);
    let good_body = json!({"model":"swarm/runtime","stream":true,"messages":[{"role":"user","content":"x"}]});
    let mut missing = model_params(&fx, good_body.clone());
    missing.as_object_mut().unwrap().remove("memberSessionToken");
    let err = fx.client.request("model.request", missing).unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden);
    let mut bad_token = model_params(&fx, good_body.clone());
    bad_token["fencingToken"] = json!(fx.token + 1);
    assert!(fx.client.request("model.request", bad_token).is_err());
    let bad_stream = model_params(&fx, json!({"model":"swarm/runtime","stream":false,"messages":[]}));
    assert!(fx.client.request("model.request", bad_stream).is_err());
    let mut paused_session = fx.session_token.clone();
    fx.client.request("member.session.revoke", json!({"sessionId": fx.client.request("member.session.list", json!({"swarmId":fx.swarm_id})).unwrap()["sessions"][0]["sessionId"]})).unwrap();
    let mut revoked = model_params(&fx, good_body.clone());
    revoked["memberSessionToken"] = json!(paused_session);
    assert_eq!(fx.client.request("model.request", revoked).unwrap_err().code, ErrorCode::Forbidden);
    // Forbidden policy blocks even with a fresh valid session.
    paused_session = fx.client.request("member.session.create", json!({"swarmId":fx.swarm_id,"memberId":fx.member_id,"ttlMs":60000})).unwrap()["token"].as_str().unwrap().to_string();
    let mut denied = model_params(&fx, good_body.clone());
    denied["memberSessionToken"] = json!(paused_session);
    let err = fx.client.request("model.request", denied).unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert!(err.to_string().to_lowercase().contains("denied") || !err.details.is_null(), "{err:?}");
    let events = fx.client.request("audit.query", json!({"swarmId":fx.swarm_id,"limit":500})).unwrap();
    assert!(events["events"].as_array().unwrap().iter().any(|e| e["kind"] == "action.denied"));
    assert!(listener.accept().is_err(), "request must never reach upstream");
    let _ = fx.client.request("runtime.shutdown", json!({"graceMs": 200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}


#[test]
fn model_request_rejects_secret_host_mismatch_before_upstream() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let var = format!("TANGO_TEST_MODEL_KEY_HOST_{}", std::process::id());
    std::env::set_var(&var, "upstream-secret-host");
    let cfg = SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            ..ModelProxyConfig::default()
        }),
        ..SwarmConfig::default()
    };
    let (_t, srv, fx) = setup(cfg, "model-proxy-host");
    fx.client.request("secret.register", json!({
        "name":"provider-key","source":"environment","variable":var,"swarmId":fx.swarm_id,
        "allowedHosts":["api.example.com"],"injectHeader":"Authorization","injectFormat":"Bearer {value}"
    })).unwrap();
    let err = fx.client.request("model.request", model_params(&fx, json!({
        "model":"swarm/runtime","stream":true,"messages":[{"role":"user","content":"x"}]
    }))).unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert!(listener.accept().is_err(), "host mismatch must not contact upstream");
    let _ = fx.client.request("runtime.shutdown", json!({"graceMs": 200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}

#[test]
fn model_request_approval_denial_fails_closed_and_approval_resumes_once() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let var = format!("TANGO_TEST_MODEL_KEY_APPROVAL_{}", std::process::id());
    std::env::set_var(&var, "upstream-secret-approval");
    let cfg = SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            ..ModelProxyConfig::default()
        }),
        risk_policy: RiskPolicy {
            forbidden_kinds: vec![],
            require_approval_kinds: vec!["model.request".into()],
        },
        ..SwarmConfig::default()
    };
    let (_t, srv, fx) = setup(cfg, "model-proxy-approval");
    register_secret(&fx.client, &fx, port, &var);
    let body = json!({"model":"swarm/runtime","stream":true,"messages":[{"role":"user","content":"approved-prompt"}]});
    let mut denied_params = model_params(&fx, body.clone());
    denied_params["idempotencyKey"] = json!("denied-key");
    let pending = fx
        .client
        .request("model.request", denied_params.clone())
        .unwrap_err();
    assert_eq!(pending.code, ErrorCode::Conflict, "{pending:?}");
    assert_eq!(pending.details["state"], "intended", "{pending:?}");
    assert_eq!(pending.details["requiresApproval"], true, "{pending:?}");
    let denied_id = pending.details["approvalId"].as_str().unwrap().to_string();
    fx.client
        .request(
            "approval.decide",
            json!({
                "approvalId": denied_id, "approved": false, "decidedBy": "user", "reason": "no"
            }),
        )
        .unwrap();
    let denied = fx
        .client
        .request("model.request", denied_params)
        .unwrap_err();
    assert_eq!(denied.code, ErrorCode::Conflict, "{denied:?}");
    assert_eq!(denied.details["approvalStatus"], "denied", "{denied:?}");
    listener.set_nonblocking(true).unwrap();
    assert!(
        listener.accept().is_err(),
        "denied approval must not reach upstream"
    );
    listener.set_nonblocking(false).unwrap();

    let mut approved_params = model_params(&fx, body);
    approved_params["idempotencyKey"] = json!("approved-key");
    let pending = fx
        .client
        .request("model.request", approved_params.clone())
        .unwrap_err();
    assert_eq!(pending.code, ErrorCode::Conflict, "{pending:?}");
    let approved_id = pending.details["approvalId"].as_str().unwrap().to_string();
    fx.client
        .request(
            "approval.decide",
            json!({
                "approvalId": approved_id, "approved": true, "decidedBy": "user", "reason": "ok"
            }),
        )
        .unwrap();
    let provider = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let raw = read_request(&mut stream);
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"approved-ok\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n"
        );
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse.len(), sse).unwrap();
        stream.flush().unwrap();
        drop(stream);
        listener.set_nonblocking(true).unwrap();
        assert!(
            listener.accept().is_err(),
            "completed model request must not replay upstream"
        );
        raw
    });
    let resumed = fx
        .client
        .request("model.request", approved_params.clone())
        .unwrap();
    assert_eq!(resumed["status"], 200, "{resumed}");
    assert!(
        resumed["body"].as_str().unwrap().contains("approved-ok"),
        "{resumed}"
    );
    assert!(
        resumed["body"].as_str().unwrap().contains("[DONE]"),
        "{resumed}"
    );
    let raw = provider.join().unwrap();
    assert!(
        raw.contains("Authorization: Bearer upstream-secret-approval"),
        "{raw}"
    );
    assert!(raw.contains("\"model\":\"provider-model\""), "{raw}");
    assert!(raw.contains("approved-prompt"), "{raw}");
    let replay = fx
        .client
        .request("model.request", approved_params)
        .unwrap_err();
    assert_eq!(replay.code, ErrorCode::Conflict, "{replay:?}");
    let actions = fx
        .client
        .request("action.list", json!({"swarmId": fx.swarm_id}))
        .unwrap();
    let items = actions["actions"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{actions}");
    assert_eq!(
        items.iter().filter(|a| a["state"] == "succeeded").count(),
        1,
        "{actions}"
    );
    let events = fx
        .client
        .request("audit.query", json!({"swarmId": fx.swarm_id, "limit": 500}))
        .unwrap();
    let kinds: Vec<String> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["kind"].as_str().map(str::to_string))
        .collect();
    assert!(kinds.iter().any(|k| k == "approval.decided"), "{kinds:?}");
    assert!(
        kinds.iter().any(|k| k == "model.request_dispatched"),
        "{kinds:?}"
    );
    assert!(
        kinds.iter().any(|k| k == "model.request_completed"),
        "{kinds:?}"
    );
    assert!(!events.to_string().contains("approved-prompt"));
    assert!(!events.to_string().contains("upstream-secret-approval"));
    let _ = fx
        .client
        .request("runtime.shutdown", json!({"graceMs": 200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}

#[test]
fn model_request_retries_429_twice_with_bounded_backoff_then_succeeds() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let provider = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut attempts = 0usize;
        while attempts < 4 && std::time::Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = read_request(&mut stream);
                    attempts += 1;
                    if attempts < 3 {
                        let body = "rate limited";
                        let _ = write!(
                            stream,
                            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.flush();
                    } else {
                        let sse = concat!(
                            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"retry-ok\"},\"finish_reason\":null}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1}}\n\n",
                            "data: [DONE]\n\n"
                        );
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            sse.len(),
                            sse
                        );
                        let _ = stream.flush();
                        break;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        attempts
    });
    let var = format!("TANGO_TEST_MODEL_429_KEY_{}", std::process::id());
    std::env::set_var(&var, "retry-secret");
    let cfg = SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            ..ModelProxyConfig::default()
        }),
        ..SwarmConfig::default()
    };
    let (_t, srv, fx) = setup(cfg, "model-proxy-429-retry");
    register_secret(&fx.client, &fx, port, &var);
    let result = fx
        .client
        .request(
            "model.request",
            model_params(
                &fx,
                json!({"model":"swarm/runtime","stream":true,"messages":[{"role":"user","content":"retry"}]}),
            ),
        )
        .unwrap();
    assert_eq!(result["status"], 200, "{result}");
    assert!(result["body"].as_str().unwrap().contains("retry-ok"), "{result}");
    assert_eq!(provider.join().unwrap(), 3);
    let _ = fx.client.request("runtime.shutdown", json!({"graceMs": 200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}
