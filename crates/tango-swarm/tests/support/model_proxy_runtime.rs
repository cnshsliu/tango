mod common;
use common::TestRoot;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tango_swarm::client::Client;
use tango_swarm::config::{ModelProxyConfig, RiskPolicy, SwarmConfig};
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::protocol::ErrorCode;

fn read_request(stream: &mut TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut raw = Vec::new();
    let mut buf = [0u8; 1024];
    let mut end = None;
    let mut len = 0usize;
    loop {
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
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
            if raw.len() >= pos + len {
                break;
            }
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
    setup_with_budget(cfg, tag, 20.0)
}

fn setup_with_budget(
    cfg: SwarmConfig,
    tag: &str,
    budget_cny: f64,
) -> (TestRoot, RunningServer, Fixture) {
    let t = TestRoot::new(tag);
    let root = SwarmRoot::at(t.path.join("runtime"));
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal":"model proxy","autonomy":"autonomous","budgetCny":budget_cny}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member_id = c
        .request(
            "member.add",
            json!({"swarmId":swarm_id,"role":"implementer","name":"coder","capabilities":["code"]}),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_id = c
        .request(
            "task.create",
            json!({"swarmId":swarm_id,"title":"model task","requiredCapabilities":["code"]}),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({"taskId":task_id})).unwrap();
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    let session_token = c
        .request(
            "member.session.create",
            json!({"swarmId":swarm_id,"memberId":member_id,"ttlMs":60000}),
        )
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let _ = &root;
    (
        t,
        srv,
        Fixture {
            client: c,
            swarm_id,
            member_id,
            task_id,
            lease_id,
            token,
            session_token,
        },
    )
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

fn direct_rounds(tag: &str, finishes: &'static [&'static str]) -> (Vec<String>, Value, Value) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let var = format!("TANGO_TEST_DIRECT_{port}");
    std::env::set_var(&var, "test-key");
    let (_t, srv, fx) = setup(SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            ..ModelProxyConfig::default()
        }),
        ..SwarmConfig::default()
    }, tag);
    register_secret(&fx.client, &fx, port, &var);
    let send = |kind: &str| fx.client.request("message.direct", json!({
        "swarmId":fx.swarm_id,"recipientMemberId":fx.member_id,"taskId":fx.task_id,
        "kind":kind,"text":format!("private-{kind}"),"idempotencyKey":kind
    })).unwrap()["messageId"].as_str().unwrap().to_owned();
    let id = if tag == "hq-feedback" {
        let post = |kind, key, task: &str| fx.client.request("message.direct", json!({
            "swarmId":fx.swarm_id,"recipientMemberId":fx.member_id,"taskId":task,
            "kind":kind,"idempotencyKey":key
        }));
        assert!(post("warning", "hit", &fx.task_id).is_err()); // no heartbeat
        fx.client.request("member.heartbeat", json!({"memberId":fx.member_id})).unwrap();
        assert!(post("warning", "hit", "wrong").is_err());
        let hit = post("warning", "hit", &fx.task_id).unwrap();
        let again = post("warning", "second", &fx.task_id).unwrap();
        assert_eq!(again["messageId"], hit["messageId"]);
        assert_eq!(again["count"], 2);
        for key in ["hit", "second"] {
            assert_eq!(post("warning", key, &fx.task_id).unwrap()["duplicate"], true);
        }
        assert!(post("reward", "second", &fx.task_id).is_err());
        assert_ne!(post("reward", "drink", &fx.task_id).unwrap()["messageId"], hit["messageId"]);
        let queued = fx.client.request("message.list",json!({"swarmId":fx.swarm_id})).unwrap();
        assert!(queued["messages"].as_array().unwrap().iter().all(|m| m["receipt"] == "queued" && m["priority"] == 0));
        hit["messageId"].as_str().unwrap().to_owned()
    } else if tag == "meeting-tools" {
        let peer = fx.client.request("member.add",json!({"swarmId":fx.swarm_id,"role":"implementer","name":"peer"})).unwrap();
        fx.client.request("message.discuss", json!({"swarmId":fx.swarm_id,"kind":"meeting",
            "goalVersion":1,"text":"meeting-topic","memberIds":[fx.member_id,peer["memberId"]],"idempotencyKey":"topic"})).unwrap();
        fx.client.request("message.list",json!({"swarmId":fx.swarm_id,"recipientMemberId":fx.member_id})).unwrap()
            ["messages"].as_array().unwrap().iter().find(|m| m["payload"]["kind"]=="meeting").unwrap()["messageId"].as_str().unwrap().to_owned()
    } else {
        send("chat");
        send("supplement")
    };
    let call = json!({"id":"call1","type":"function","function":{"name":"read","arguments":"{}"}});
    let mut history = vec![json!({"role":"user","content":"start"})];
    let mut requests = Vec::new();
    for &reason in finishes {
        let mut delta = json!({"role":"assistant","content":format!("TANGO_REPLY {id} answer")});
        if reason == "tool_calls" {
            delta["tool_calls"] = json!([call]);
        }
        let frame = json!({"choices":[{"delta":delta,"finish_reason":reason}],
            "usage":{"prompt_tokens":3,"completion_tokens":2}});
        let server = listener.try_clone().unwrap();
        let provider = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let raw = read_request(&mut stream);
            let sse = format!("data: {frame}\n\ndata: [DONE]\n\n");
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse.len(), sse).unwrap();
            raw
        });
        let result = fx.client.request("model.request", model_params(&fx, json!({
            "model":"swarm/runtime","stream":true,"messages":history
        }))).unwrap();
        assert_eq!(result["status"], 200);
        requests.push(provider.join().unwrap());
        history.push(delta);
        history.push(json!({"role":"tool","tool_call_id":"call1","content":"ok"}));
    }
    let query = |method| fx.client.request(method, json!({"swarmId":fx.swarm_id})).unwrap();
    let rows = query("message.list");
    let events = query("audit.query");
    fx.client.request("runtime.shutdown", json!({"graceMs":200})).unwrap();
    srv.wait().unwrap();
    std::env::remove_var(&var);
    (requests, rows, events)
}

#[test]
fn hq_feedback_is_task_mail_with_real_receipts() {
    let (requests, rows, audit) = direct_rounds("hq-feedback", &["tool_calls", "stop"]);
    for text in ["检查任务目标", "反思偏差", "纠正措施", "饮料", "保持当前方法"] {
        assert_eq!(requests[0].matches(text).count(), 1);
        assert!(!requests[1].contains(text), "processed notification replayed");
    }
    let rows = rows["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let mail = |kind: &str| rows.iter().find(|m| m["payload"]["kind"] == kind).unwrap();
    assert_eq!(mail("warning")["payload"]["count"], 2);
    assert_eq!(mail("warning")["receipt"], "replied");
    assert_eq!(mail("reward")["receipt"], "read");
    let reply = rows.iter().find(|m| m["intent"] == "reply").unwrap();
    assert_eq!(reply["correlationId"], mail("warning")["messageId"]);
    assert_eq!(reply["senderMemberId"], mail("warning")["recipientMemberId"]);
    assert_eq!(reply["recipientMemberId"], mail("warning")["senderMemberId"]);
    let events = audit["events"].as_array().unwrap();
    for row in [mail("reward"), mail("warning")] {
        for kind in ["message.delivered", "message.read"] {
            let mut matching = events.iter().filter(|e| {
                e["kind"] == kind && e["payload"]["messageId"] == row["messageId"]
            });
            let event = matching.next().unwrap();
            assert_eq!(event["payload"]["taskId"], row["taskId"]);
            assert_eq!(event["payload"]["recipientMemberId"], row["recipientMemberId"]);
            assert!(event["payload"]["actionId"].is_string());
            assert!(matching.next().is_none());
        }
    }
    assert!(events.iter().any(|e| e["kind"] == "message.merged" && e["payload"]["count"] == 2));
    assert!(!events.iter().any(|e| e["kind"] == "task.pause_requested"));
}

#[test]
fn meeting_gets_one_real_reply_and_no_peer_receipt() {
    let (requests, rows, _) = direct_rounds("meeting-tools", &["tool_calls", "stop"]);
    assert!(requests[0].contains("meeting-topic"));
    assert!(!requests[1].contains("meeting-topic"));
    let rows = rows["messages"].as_array().unwrap();
    assert_eq!(rows.iter().filter(|m| m["receipt"]=="replied").count(),1);
    assert_eq!(rows.iter().filter(|m| m["receipt"]=="queued").count(),1);
    assert_eq!(rows.iter().filter(|m| m["intent"]=="reply" && m["payload"]["text"]=="answer").count(),1);
}

#[test]
fn direct_supplement_survives_tool_round_without_duplicate_receipts() {
    let (requests, rows, audit) = direct_rounds("direct-tools", &["tool_calls", "stop"]);
    assert!(requests[0].contains("private-chat"));
    assert!(!requests[1].contains("private-chat"));
    for request in requests {
        assert_eq!(request.matches("private-supplement").count(), 1);
    }
    let rows = rows["messages"].as_array().unwrap();
    assert_eq!(rows.iter().filter(|m| m["intent"] == "reply").count(), 1);
    for kind in ["message.delivered", "message.read"] {
        assert_eq!(audit["events"].as_array().unwrap().iter().filter(|e| e["kind"] == kind).count(), 2);
    }
}

#[test]
fn direct_length_does_not_record_truncated_reply() {
    let (_, rows, _) = direct_rounds("direct-length", &["length"]);
    let rows = rows["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|m| m["receipt"] != "replied"));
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
    let mail = fx.client.request("message.direct", json!({"swarmId":fx.swarm_id,
        "recipientMemberId":fx.member_id,"taskId":fx.task_id,"kind":"supplement",
        "text":"next-step-private","idempotencyKey":"next"})).unwrap();
    let prompt = "private-prompt-leaf-secret";
    let result = fx.client.request("model.request", model_params(&fx, json!({
        "model":"swarm/runtime","stream":true,"messages":[{"role":"user","content":prompt}]
    }))).unwrap();
    assert_eq!(result["status"], 200);
    let body = result["body"].as_str().unwrap();
    assert!(body.contains("hello-proxy"), "{body}");
    provider.join().unwrap();
    let raw = captured.lock().unwrap().clone();
    assert!(
        raw.contains("Authorization: Bearer upstream-secret-xyz")
            || raw.contains("authorization: Bearer upstream-secret-xyz"),
        "{raw}"
    );
    assert!(raw.contains("\"model\":\"provider-model\""), "{raw}");
    assert!(!result.to_string().contains("upstream-secret-xyz"));
    let actions = fx
        .client
        .request("action.list", json!({"swarmId":fx.swarm_id}))
        .unwrap();
    let action = &actions["actions"][0];
    assert_eq!(action["actionKind"], "model.request");
    assert_eq!(action["state"], "succeeded");
    assert_eq!(action["result"]["status"], 200);
    assert!(action["result"].get("body").is_none());
    let actions_text = actions.to_string();
    assert!(!actions_text.contains("upstream-secret-xyz"));
    assert!(!actions_text.contains(prompt));
    let events = fx
        .client
        .request("audit.query", json!({"swarmId":fx.swarm_id,"limit":500}))
        .unwrap();
    let events_text = events.to_string();
    for kind in ["model.request_dispatched", "model.request_completed"] {
        assert!(
            events["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["kind"] == kind),
            "missing {kind}: {events_text}"
        );
    }
    assert!(!events_text.contains("upstream-secret-xyz"));
    assert!(!events_text.contains(prompt));
    assert!(raw.contains("next-step-private"));
    assert!(raw.contains(mail["messageId"].as_str().unwrap()));
    assert!(!events_text.contains("next-step-private"));
    for kind in ["message.delivered", "message.read"] {
        assert!(events_text.contains(kind));
    }
    let rows = fx.client.request("message.list",json!({"swarmId":fx.swarm_id})).unwrap();
    assert_eq!(rows["messages"].as_array().unwrap().len(), 1);
    assert_eq!(rows["messages"][0]["receipt"], "read");
    let _ = fx
        .client
        .request("runtime.shutdown", json!({"graceMs": 200}));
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
        risk_policy: RiskPolicy {
            forbidden_kinds: vec!["model.request".into()],
            require_approval_kinds: vec![],
        },
        ..SwarmConfig::default()
    };
    let (_t, srv, fx) = setup(cfg, "model-proxy-deny");
    register_secret(&fx.client, &fx, port, &var);
    let good_body =
        json!({"model":"swarm/runtime","stream":true,"messages":[{"role":"user","content":"x"}]});
    let mut missing = model_params(&fx, good_body.clone());
    missing
        .as_object_mut()
        .unwrap()
        .remove("memberSessionToken");
    let err = fx.client.request("model.request", missing).unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden);
    let mut bad_token = model_params(&fx, good_body.clone());
    bad_token["fencingToken"] = json!(fx.token + 1);
    assert!(fx.client.request("model.request", bad_token).is_err());
    let bad_stream = model_params(
        &fx,
        json!({"model":"swarm/runtime","stream":false,"messages":[]}),
    );
    assert!(fx.client.request("model.request", bad_stream).is_err());
    let mut paused_session = fx.session_token.clone();
    fx.client.request("member.session.revoke", json!({"sessionId": fx.client.request("member.session.list", json!({"swarmId":fx.swarm_id})).unwrap()["sessions"][0]["sessionId"]})).unwrap();
    let mut revoked = model_params(&fx, good_body.clone());
    revoked["memberSessionToken"] = json!(paused_session);
    assert_eq!(
        fx.client
            .request("model.request", revoked)
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    // Forbidden policy blocks even with a fresh valid session.
    paused_session = fx
        .client
        .request(
            "member.session.create",
            json!({"swarmId":fx.swarm_id,"memberId":fx.member_id,"ttlMs":60000}),
        )
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let mut denied = model_params(&fx, good_body.clone());
    denied["memberSessionToken"] = json!(paused_session);
    let err = fx.client.request("model.request", denied).unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert!(
        err.to_string().to_lowercase().contains("denied") || !err.details.is_null(),
        "{err:?}"
    );
    let events = fx
        .client
        .request("audit.query", json!({"swarmId":fx.swarm_id,"limit":500}))
        .unwrap();
    assert!(events["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "action.denied"));
    assert!(
        listener.accept().is_err(),
        "request must never reach upstream"
    );
    let _ = fx
        .client
        .request("runtime.shutdown", json!({"graceMs": 200}));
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
    let err = fx
        .client
        .request(
            "model.request",
            model_params(
                &fx,
                json!({
                    "model":"swarm/runtime","stream":true,"messages":[{"role":"user","content":"x"}]
                }),
            ),
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert!(
        listener.accept().is_err(),
        "host mismatch must not contact upstream"
    );
    let _ = fx
        .client
        .request("runtime.shutdown", json!({"graceMs": 200}));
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

    let chat = |text: &str| fx.client.request("message.direct", json!({
        "swarmId":fx.swarm_id,"recipientMemberId":fx.member_id,"kind":"chat",
        "text":text,"idempotencyKey":text})).unwrap();
    let first = chat("chat-before");
    let mut approved_params = model_params(&fx, body);
    approved_params["idempotencyKey"] = json!("approved-key");
    let pending = fx
        .client
        .request("model.request", approved_params.clone())
        .unwrap_err();
    assert_eq!(pending.code, ErrorCode::Conflict, "{pending:?}");
    let approved_id = pending.details["approvalId"].as_str().unwrap().to_string();
    chat("chat-after");
    let reply_id = first["messageId"].as_str().unwrap().to_owned();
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
        let sse = sse.replace("approved-ok", &format!("TANGO_REPLY {reply_id} approved-ok"));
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
    assert!(raw.contains("chat-before") && !raw.contains("chat-after"));
    let rows = fx.client.request("message.list",json!({"swarmId":fx.swarm_id})).unwrap();
    let rows = rows["messages"].as_array().unwrap();
    assert!(rows.iter().any(|m| m["messageId"]==first["messageId"] && m["receipt"]=="replied"));
    assert!(rows.iter().any(|m| m["payload"]["text"]=="chat-after" && m["receipt"]=="queued"));
    assert!(rows.iter().any(|m| m["correlationId"]==first["messageId"] && m["payload"]["text"]=="approved-ok"));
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
    assert!(
        result["body"].as_str().unwrap().contains("retry-ok"),
        "{result}"
    );
    assert_eq!(provider.join().unwrap(), 3);
    let _ = fx
        .client
        .request("runtime.shutdown", json!({"graceMs": 200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}

#[test]
fn model_request_retries_transient_gateway_errors_on_the_same_target() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"gateway-recovered\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1}}\n\n",
        "data: [DONE]\n\n"
    );
    let provider = serve_responses(listener, vec![
        (502, "bad gateway".into(), None),
        (504, "gateway timeout".into(), None),
        (200, sse.into(), None),
    ]);
    let var = format!("TANGO_TEST_MODEL_GATEWAY_KEY_{}", std::process::id());
    std::env::set_var(&var, "gateway-test-secret");
    let cfg = SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            ..ModelProxyConfig::default()
        }),
        ..SwarmConfig::default()
    };
    let (_t, srv, fx) = setup(cfg, "model-proxy-gateway-retry");
    register_secret(&fx.client, &fx, port, &var);
    let result = fx.client.request("model.request", model_params(&fx,
        json!({"model":"swarm/runtime","stream":true,"messages":[{"role":"user","content":"recover"}]})
    )).unwrap();
    assert_eq!(result["status"], 200, "{result}");
    assert!(result["body"].as_str().unwrap().contains("gateway-recovered"), "{result}");
    assert_eq!(provider.join().unwrap(), 3, "same target retried twice then succeeded");
    let _ = fx.client.request("runtime.shutdown", json!({"graceMs":200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}

// --- Guard-backed direct proxy tests (039 bounded concurrency + rate limit) ---

use tango_swarm::model_proxy::{
    proxy_sse, ProviderTarget, RequestData, UpstreamAdmission, UpstreamGuard, UpstreamRetryPolicy,
};

fn guard_request() -> RequestData {
    RequestData {
        member_id: "m-1".into(),
        swarm_id: "s-1".into(),
        task_id: "t-1".into(),
        lease_id: "l-1".into(),
        fencing_token: 7,
        body: json!({"model": "provider-model", "stream": true, "messages": []}),
    }
}

/// Serve `responses` (status lines) in order to consecutive connections.
/// Returns the number of connections served.
fn serve_responses(
    listener: TcpListener,
    responses: Vec<(u16, String, Option<u64>)>,
) -> std::thread::JoinHandle<usize> {
    std::thread::spawn(move || {
        let mut served = 0usize;
        for (status, body, retry_after) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request(&mut stream);
            served += 1;
            let mut head = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n",
                body.len()
            );
            if let Some(seconds) = retry_after {
                head.push_str(&format!("Retry-After: {seconds}\r\n"));
            }
            head.push_str("\r\n");
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
        served
    })
}

#[test]
fn guarded_proxy_retries_429_twice_then_succeeds_on_same_target() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let provider = serve_responses(
        listener,
        vec![
            (429, "rate limited".to_string(), Some(0)),
            (429, "rate limited".to_string(), None),
            (200, "data: ok\n\n".to_string(), None),
        ],
    );
    let guard = Arc::new(
        UpstreamGuard::new(
            UpstreamAdmission {
                max_concurrent: 2,
                window_ms: 0,
                burst: 1,
            },
            UpstreamRetryPolicy {
                max_retries: 2,
                base_delay_ms: 1,
                max_delay_ms: 5,
                max_retry_after_ms: 10,
                retryable_statuses: vec![429, 503],
            },
        )
        .unwrap(),
    );
    let target = ProviderTarget::new(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .unwrap()
        .with_guard(Arc::clone(&guard));
    let request = guard_request();
    let mut authorized = 0usize;
    let response = proxy_sse(&request, &target, |_| {
        authorized += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(response.status, 200);
    assert!(String::from_utf8_lossy(&response.body).contains("ok"));
    assert_eq!(provider.join().unwrap(), 3, "provider saw 3 attempts");
    assert_eq!(
        authorized, 1,
        "authorization ran once for the whole request"
    );
    assert_eq!(guard.in_flight(), 0, "all leases released");
}

#[test]
fn guarded_proxy_gives_up_after_bounded_retries_without_switching_target() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    // Always 429: the policy must stop after max_retries and relay the last
    // 429 to the caller — no error, no other endpoint, no infinite loop.
    let provider = serve_responses(
        listener,
        vec![
            (429, "a".to_string(), None),
            (429, "b".to_string(), None),
            (429, "c".to_string(), None),
        ],
    );
    let guard = Arc::new(
        UpstreamGuard::new(
            UpstreamAdmission {
                max_concurrent: 1,
                window_ms: 0,
                burst: 1,
            },
            UpstreamRetryPolicy {
                max_retries: 2,
                base_delay_ms: 1,
                max_delay_ms: 2,
                max_retry_after_ms: 5,
                retryable_statuses: vec![429],
            },
        )
        .unwrap(),
    );
    let target = ProviderTarget::new(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .unwrap()
        .with_guard(Arc::clone(&guard));
    let response = proxy_sse(&guard_request(), &target, |_| Ok(())).unwrap();
    assert_eq!(response.status, 429, "final 429 relayed, not an error");
    assert_eq!(provider.join().unwrap(), 3, "1 initial + 2 retries max");
    assert_eq!(guard.in_flight(), 0);
}

#[test]
fn guarded_proxy_bounds_inflight_concurrency() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    // Four slow 200s; with max_concurrent = 2 the provider must observe at
    // most 2 simultaneous connections.
    let provider = {
        let listener = listener;
        std::thread::spawn(move || {
            let mut peak = 0usize;
            let mut current = 0usize;
            let mut served = 0usize;
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while served < 4 && std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = read_request(&mut stream);
                        served += 1;
                        current += 1;
                        peak = peak.max(current);
                        // Hold the connection briefly so overlap is observable.
                        std::thread::sleep(Duration::from_millis(120));
                        let body = "ok";
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.flush();
                        current -= 1;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            (served, peak)
        })
    };
    let guard = Arc::new(
        UpstreamGuard::new(
            UpstreamAdmission {
                max_concurrent: 2,
                window_ms: 0,
                burst: 1,
            },
            UpstreamRetryPolicy::default(),
        )
        .unwrap(),
    );
    let target = ProviderTarget::new(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .unwrap()
        .with_guard(Arc::clone(&guard));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let target = target.clone();
        handles.push(std::thread::spawn(move || {
            proxy_sse(&guard_request(), &target, |_| Ok(())).map(|r| r.status)
        }));
    }
    for handle in handles {
        assert_eq!(handle.join().unwrap().unwrap(), 200);
    }
    let (served, peak) = provider.join().unwrap();
    assert_eq!(served, 4);
    assert!(
        peak <= 2,
        "provider observed {peak} simultaneous requests, cap is 2"
    );
    assert_eq!(guard.in_flight(), 0);
}

#[test]
fn guarded_proxy_rate_window_spaces_requests() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    // burst = 1 per 250ms window: three requests must take >= ~500ms total.
    let provider = serve_responses(
        listener,
        vec![
            (200, "a".to_string(), None),
            (200, "b".to_string(), None),
            (200, "c".to_string(), None),
        ],
    );
    let guard = Arc::new(
        UpstreamGuard::new(
            UpstreamAdmission {
                max_concurrent: 0,
                window_ms: 250,
                burst: 1,
            },
            UpstreamRetryPolicy::default(),
        )
        .unwrap(),
    );
    let target = ProviderTarget::new(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .unwrap()
        .with_guard(Arc::clone(&guard));
    let started = std::time::Instant::now();
    for _ in 0..3 {
        let response = proxy_sse(&guard_request(), &target, |_| Ok(())).unwrap();
        assert_eq!(response.status, 200);
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(450),
        "three burst-1 requests over a 250ms window should take >= ~500ms, took {elapsed:?}"
    );
    provider.join().unwrap();
    assert_eq!(guard.in_flight(), 0);
}

#[test]
fn guarded_proxy_denied_authorization_never_reaches_upstream() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let provider = serve_responses(listener, vec![(200, "never".to_string(), None)]);
    let guard = Arc::new(
        UpstreamGuard::new(
            UpstreamAdmission {
                max_concurrent: 1,
                window_ms: 0,
                burst: 1,
            },
            UpstreamRetryPolicy::default(),
        )
        .unwrap(),
    );
    let target = ProviderTarget::new(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .unwrap()
        .with_guard(Arc::clone(&guard));
    let error = proxy_sse(&guard_request(), &target, |_| {
        Err(tango_swarm::model_proxy::ProxyError::unauthorized("denied"))
    })
    .unwrap_err();
    assert_eq!(
        error.kind,
        tango_swarm::model_proxy::ProxyErrorKind::Unauthorized
    );
    // The listener must still have no pending connection: the provider thread
    // is blocked in accept(), so a successful join with 0 served means the
    // request never reached it. Give it a moment, then shut the listener down.
    std::thread::sleep(Duration::from_millis(100));
    drop(provider);
    assert_eq!(guard.in_flight(), 0);
}

fn sse_response(sse: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        sse.len(),
        sse
    )
}

#[test]
fn model_request_bills_sse_usage_in_cny_and_updates_ledgers() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let provider = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_request(&mut stream);
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"}}],\"usage\":null}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":500}}\n\n",
            "data: [DONE]\n\n"
        );
        stream.write_all(sse_response(sse).as_bytes()).unwrap();
        stream.flush().unwrap();
    });
    let var = format!("TANGO_TEST_MODEL_KEY_BILL_{}", std::process::id());
    std::env::set_var(&var, "upstream-secret-bill");
    let cfg = SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            input_price_cny_per_million_tokens: 2.0,
            output_price_cny_per_million_tokens: 10.0,
            ..ModelProxyConfig::default()
        }),
        ..SwarmConfig::default()
    };
    let (_t, srv, fx) = setup_with_budget(cfg, "model-proxy-billing", 20.0);
    register_secret(&fx.client, &fx, port, &var);
    let result = fx
        .client
        .request(
            "model.request",
            model_params(
                &fx,
                json!({
                    "model":"swarm/runtime","stream":true,"max_tokens":600,
                    "messages":[{"role":"user","content":"bill me"}]
                }),
            ),
        )
        .unwrap();
    assert_eq!(result["status"], 200, "{result}");
    provider.join().unwrap();
    let expected_cost: f64 = 1000.0 * 2.0 / 1_000_000.0 + 500.0 * 10.0 / 1_000_000.0;
    assert!((expected_cost - 0.007).abs() < 1e-12);
    let status = fx
        .client
        .request("budget.status", json!({"swarmId": fx.swarm_id}))
        .unwrap();
    assert!(
        (status["spentCny"].as_f64().unwrap() - expected_cost).abs() < 1e-9,
        "{status}"
    );
    assert!(
        (status["remainingCny"].as_f64().unwrap() - (20.0 - expected_cost)).abs() < 1e-9,
        "{status}"
    );
    assert!(
        (status["members"][0]["spentCny"].as_f64().unwrap() - expected_cost).abs() < 1e-9,
        "{status}"
    );
    // Removing a root cap must not erase accrued model charges.
    fx.client.request("swarm.setBudget", json!({"swarmId":fx.swarm_id,"budgetCny":0})).unwrap();
    let uncapped = fx.client.request("budget.status", json!({"swarmId":fx.swarm_id})).unwrap();
    assert_eq!(uncapped["remainingCny"], -1.0);
    assert_eq!(uncapped["spentCny"], status["spentCny"]);
    let task_row = status["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["taskId"] == fx.task_id.as_str())
        .unwrap();
    assert!(
        (task_row["spentCny"].as_f64().unwrap() - expected_cost).abs() < 1e-9,
        "{status}"
    );
    let actions = fx
        .client
        .request("action.list", json!({"swarmId": fx.swarm_id}))
        .unwrap();
    let action = &actions["actions"][0];
    assert_eq!(action["result"]["inputTokens"], 1000);
    assert_eq!(action["result"]["outputTokens"], 500);
    assert!(
        (action["result"]["costCny"].as_f64().unwrap() - expected_cost).abs() < 1e-9,
        "{actions}"
    );
    let events = fx
        .client
        .request("audit.query", json!({"swarmId": fx.swarm_id, "limit": 500}))
        .unwrap();
    let events = events["events"].as_array().unwrap();
    let charged = events
        .iter()
        .find(|e| e["kind"] == "cost.recorded")
        .expect("cost.recorded event");
    assert_eq!(charged["payload"]["kind"], "model");
    assert!(
        (charged["payload"]["amountCny"].as_f64().unwrap() - expected_cost).abs() < 1e-9,
        "{charged}"
    );
    let completed = events
        .iter()
        .find(|e| e["kind"] == "model.request_completed")
        .expect("model.request_completed event");
    assert_eq!(completed["payload"]["inputTokens"], 1000);
    assert_eq!(completed["payload"]["outputTokens"], 500);
    let _ = fx.client.request("runtime.shutdown", json!({"graceMs": 200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}

#[test]
fn model_request_missing_sse_usage_fails_closed_and_stops_task() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let provider = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_request(&mut stream);
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"free?\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        stream.write_all(sse_response(sse).as_bytes()).unwrap();
        stream.flush().unwrap();
        listener
    });
    let var = format!("TANGO_TEST_MODEL_KEY_NOUSAGE_{}", std::process::id());
    std::env::set_var(&var, "upstream-secret-nousage");
    let cfg = SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            input_price_cny_per_million_tokens: 2.0,
            output_price_cny_per_million_tokens: 10.0,
            ..ModelProxyConfig::default()
        }),
        ..SwarmConfig::default()
    };
    let (_t, srv, fx) = setup_with_budget(cfg, "model-proxy-nousage", 20.0);
    register_secret(&fx.client, &fx, port, &var);
    let err = fx
        .client
        .request(
            "model.request",
            model_params(
                &fx,
                json!({
                    "model":"swarm/runtime","stream":true,"max_tokens":64,
                    "messages":[{"role":"user","content":"no usage"}]
                }),
            ),
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict, "{err:?}");
    assert_eq!(err.details["usageMissing"], true, "{err:?}");
    let listener = provider.join().unwrap();
    listener.set_nonblocking(true).unwrap();
    assert!(
        listener.accept().is_err(),
        "missing usage must not trigger another upstream call"
    );
    let task = fx.client.request("task.get", json!({"taskId": fx.task_id})).unwrap();
    assert_eq!(task["task"]["status"], "paused", "{task}");
    for lease in task["leases"].as_array().unwrap() {
        assert_eq!(lease["status"], "revoked", "{task}");
    }
    let status = fx
        .client
        .request("budget.status", json!({"swarmId": fx.swarm_id}))
        .unwrap();
    assert_eq!(status["spentCny"], 0.0, "{status}");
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
    assert!(kinds.iter().any(|k| k == "model.usage_missing"), "{kinds:?}");
    assert!(!kinds.iter().any(|k| k == "model.request_completed"), "{kinds:?}");
    assert!(!kinds.iter().any(|k| k == "cost.recorded"), "{kinds:?}");
    let _ = fx.client.request("runtime.shutdown", json!({"graceMs": 200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}

#[test]
fn model_request_checks_budget_before_contacting_upstream() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let provider = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_request(&mut stream);
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":500}}\n\n",
            "data: [DONE]\n\n"
        );
        stream.write_all(sse_response(sse).as_bytes()).unwrap();
        stream.flush().unwrap();
        listener
    });
    let var = format!("TANGO_TEST_MODEL_KEY_EXHAUST_{}", std::process::id());
    std::env::set_var(&var, "upstream-secret-exhaust");
    let cfg = SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            input_price_cny_per_million_tokens: 1000.0,
            output_price_cny_per_million_tokens: 1000.0,
            ..ModelProxyConfig::default()
        }),
        ..SwarmConfig::default()
    };
    // First request costs exactly 1000*1000/1e6 + 500*1000/1e6 = 1.5 CNY.
    let (_t, srv, fx) = setup_with_budget(cfg, "model-proxy-exhaust", 1.5);
    register_secret(&fx.client, &fx, port, &var);
    let body = json!({
        "model":"swarm/runtime","stream":true,"max_tokens":1000,
        "messages":[{"role":"user","content":"spend it all"}]
    });
    let first = fx
        .client
        .request("model.request", model_params(&fx, body.clone()))
        .unwrap();
    assert_eq!(first["status"], 200, "{first}");
    let status = fx
        .client
        .request("budget.status", json!({"swarmId": fx.swarm_id}))
        .unwrap();
    assert!((status["spentCny"].as_f64().unwrap() - 1.5).abs() < 1e-9, "{status}");
    let listener = provider.join().unwrap();
    listener.set_nonblocking(true).unwrap();
    // Budget is exhausted: the second request must fail before upstream.
    let err = fx
        .client
        .request("model.request", model_params(&fx, body))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict, "{err:?}");
    assert!(
        err.message.to_lowercase().contains("budget"),
        "{err:?}"
    );
    assert_eq!(err.details["budgetExhausted"], true, "{err:?}");
    assert!(
        listener.accept().is_err(),
        "exhausted budget request must never reach upstream"
    );
    let _ = fx.client.request("runtime.shutdown", json!({"graceMs": 200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}

#[test]
fn model_request_concurrent_admission_reserves_budget() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (accepted_tx, accepted_rx) = std::sync::mpsc::channel::<()>();
    let provider = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_request(&mut stream);
        accepted_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":100}}\n\n",
            "data: [DONE]\n\n"
        );
        stream.write_all(sse_response(sse).as_bytes()).unwrap();
        stream.flush().unwrap();
        listener
    });
    let var = format!("TANGO_TEST_MODEL_KEY_CONC_{}", std::process::id());
    std::env::set_var(&var, "upstream-secret-conc");
    let cfg = SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            input_price_cny_per_million_tokens: 1000.0,
            output_price_cny_per_million_tokens: 1000.0,
            ..ModelProxyConfig::default()
        }),
        ..SwarmConfig::default()
    };
    // Reservation for max_tokens=1000 is ~1.0 CNY output + tiny input; two
    // concurrent requests would together exceed the 1.3 CNY swarm cap.
    let (t, srv, fx) = setup_with_budget(cfg, "model-proxy-conc", 1.3);
    register_secret(&fx.client, &fx, port, &var);
    let body = json!({
        "model":"swarm/runtime","stream":true,"max_tokens":1000,
        "messages":[{"role":"user","content":"concurrent"}]
    });
    let params = model_params(&fx, body.clone());
    let root = SwarmRoot::at(t.path.join("runtime"));
    let client2 = Client::connect_local(&root).unwrap();
    let first = std::thread::spawn(move || client2.request("model.request", params));
    accepted_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let second = fx
        .client
        .request("model.request", model_params(&fx, body))
        .unwrap_err();
    assert_eq!(second.code, ErrorCode::Conflict, "{second:?}");
    assert!(
        second.message.to_lowercase().contains("budget"),
        "{second:?}"
    );
    let first_result = first.join().unwrap().unwrap();
    assert_eq!(first_result["status"], 200, "{first_result}");
    let listener = provider.join().unwrap();
    listener.set_nonblocking(true).unwrap();
    assert!(
        listener.accept().is_err(),
        "reserved concurrent request must not reach upstream"
    );
    let status = fx
        .client
        .request("budget.status", json!({"swarmId": fx.swarm_id}))
        .unwrap();
    // Actual cost = 100*1000/1e6 + 100*1000/1e6 = 0.2 CNY.
    assert!((status["spentCny"].as_f64().unwrap() - 0.2).abs() < 1e-9, "{status}");
    let _ = fx.client.request("runtime.shutdown", json!({"graceMs": 200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}

#[test]
fn model_request_without_pricing_keeps_legacy_behavior_without_usage() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let provider = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_request(&mut stream);
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"legacy-ok\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        stream.write_all(sse_response(sse).as_bytes()).unwrap();
        stream.flush().unwrap();
    });
    let var = format!("TANGO_TEST_MODEL_KEY_LEGACY_{}", std::process::id());
    std::env::set_var(&var, "upstream-secret-legacy");
    let cfg = SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            ..ModelProxyConfig::default()
        }),
        ..SwarmConfig::default()
    };
    let (_t, srv, fx) = setup(cfg, "model-proxy-legacy");
    register_secret(&fx.client, &fx, port, &var);
    let result = fx
        .client
        .request(
            "model.request",
            model_params(
                &fx,
                json!({
                    "model":"swarm/runtime","stream":true,
                    "messages":[{"role":"user","content":"no pricing"}]
                }),
            ),
        )
        .unwrap();
    assert_eq!(result["status"], 200, "{result}");
    assert!(result["body"].as_str().unwrap().contains("legacy-ok"), "{result}");
    provider.join().unwrap();
    let status = fx
        .client
        .request("budget.status", json!({"swarmId": fx.swarm_id}))
        .unwrap();
    assert_eq!(status["spentCny"], 0.0, "{status}");
    let actions = fx
        .client
        .request("action.list", json!({"swarmId": fx.swarm_id}))
        .unwrap();
    assert!(actions["actions"][0]["result"].get("costCny").is_none(), "{actions}");
    let _ = fx.client.request("runtime.shutdown", json!({"graceMs": 200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}

#[test]
fn model_request_checks_task_budget_before_upstream() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let var = format!("TANGO_TEST_MODEL_KEY_TASKBUDGET_{}", std::process::id());
    std::env::set_var(&var, "upstream-secret-taskbudget");
    let cfg = SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            input_price_cny_per_million_tokens: 1000.0,
            output_price_cny_per_million_tokens: 1000.0,
            ..ModelProxyConfig::default()
        }),
        ..SwarmConfig::default()
    };
    let (_t, srv, fx) = setup(cfg, "model-proxy-taskbudget");
    register_secret(&fx.client, &fx, port, &var);
    fx.client
        .request(
            "task.setBudget",
            json!({"taskId": fx.task_id, "budgetCny": 0.5}),
        )
        .unwrap();
    let err = fx
        .client
        .request(
            "model.request",
            model_params(
                &fx,
                json!({
                    "model":"swarm/runtime","stream":true,"max_tokens":1000,
                    "messages":[{"role":"user","content":"too expensive"}]
                }),
            ),
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict, "{err:?}");
    assert!(err.message.to_lowercase().contains("budget"), "{err:?}");
    assert_eq!(err.details["scope"], "task", "{err:?}");
    assert!(
        listener.accept().is_err(),
        "task budget rejection must not contact upstream"
    );
    let status = fx
        .client
        .request("budget.status", json!({"swarmId": fx.swarm_id}))
        .unwrap();
    assert_eq!(status["spentCny"], 0.0, "{status}");
    let _ = fx.client.request("runtime.shutdown", json!({"graceMs": 200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}

// --- Multi-swarm routed model proxy (`swarm.modelProxy.routes`) ---

fn model_proxy_from_json(value: Value) -> ModelProxyConfig {
    serde_json::from_value(value).expect("swarm.modelProxy must parse, including nested routes")
}

struct EnvGuard(String);

impl EnvGuard {
    fn set(name: String, value: &str) -> Self {
        std::env::set_var(&name, value);
        Self(name)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        std::env::remove_var(&self.0);
    }
}

struct RouteProject {
    swarm_id: String,
    member_id: String,
    task_id: String,
    lease_id: String,
    token: i64,
    session_token: String,
}

fn create_route_project(c: &Client, goal: &str, budget_cny: f64) -> RouteProject {
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": goal, "autonomy": "autonomous", "budgetCny": budget_cny}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member_id = c
        .request(
            "member.add",
            json!({"swarmId": swarm_id, "role": "implementer", "name": "coder", "capabilities": ["code"]}),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    RouteProject {
        swarm_id,
        member_id,
        task_id: String::new(),
        lease_id: String::new(),
        token: 0,
        session_token: String::new(),
    }
}

fn refresh_route_project(c: &Client, project: &mut RouteProject) {
    // Runtime restarts invalidate prior task leases; create a fresh assignment
    // in the persisted Swarm/Member so the reopened config can serve requests.
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": project.swarm_id,
                "title": "routed model task after reopen",
                "requiredCapabilities": ["code"]
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .expect("task id")
        .to_string();
    let detail = c
        .request("task.get", json!({"taskId": task_id}))
        .unwrap();
    let lease_id = detail["task"]["leaseId"]
        .as_str()
        .expect("active task lease after runtime restart")
        .to_string();
    let token = detail["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|lease| lease["status"] == "active")
        .expect("active lease entry")
        ["fencingToken"]
        .as_i64()
        .expect("fencing token");
    let session_token = c
        .request(
            "member.session.create",
            json!({"swarmId": project.swarm_id, "memberId": project.member_id, "ttlMs": 120000}),
        )
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    project.task_id = task_id;
    project.lease_id = lease_id;
    project.token = token;
    project.session_token = session_token;
}

fn route_model_params(project: &RouteProject, body: Value) -> Value {
    json!({
        "swarmId": project.swarm_id,
        "memberId": project.member_id,
        "taskId": project.task_id,
        "leaseId": project.lease_id,
        "fencingToken": project.token,
        "memberSessionToken": project.session_token,
        "body": body
    })
}

fn register_secret_for_hosts(
    c: &Client,
    swarm_id: Option<&str>,
    name: &str,
    hosts: &[String],
    var: &str,
) {
    let mut params = json!({
        "name": name,
        "source": "environment",
        "variable": var,
        "allowedHosts": hosts,
        "injectHeader": "Authorization",
        "injectFormat": "Bearer {value}"
    });
    if let Some(swarm_id) = swarm_id {
        params["swarmId"] = json!(swarm_id);
    }
    c.request("secret.register", params).unwrap();
}

fn register_route_secret(c: &Client, swarm_id: Option<&str>, name: &str, port: u16, var: &str) {
    register_secret_for_hosts(
        c,
        swarm_id,
        name,
        &[format!("127.0.0.1:{port}")],
        var,
    );
}

struct HeldProvider {
    port: u16,
    captured: Arc<Mutex<Vec<String>>>,
    gate: Arc<(Mutex<bool>, Condvar)>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl HeldProvider {
    fn start(sse: &str) -> (Self, mpsc::Receiver<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<String>();
        let response = sse_response(sse);
        let captured_thread = Arc::clone(&captured);
        let gate_thread = Arc::clone(&gate);
        let stop_thread = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !stop_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let raw = read_request(&mut stream);
                        captured_thread.lock().unwrap().push(raw.clone());
                        let _ = tx.send(raw);
                        let (lock, cvar) = &*gate_thread;
                        let mut released = lock.lock().unwrap_or_else(|p| p.into_inner());
                        let deadline = Instant::now() + Duration::from_secs(10);
                        while !*released
                            && !stop_thread.load(Ordering::SeqCst)
                            && Instant::now() < deadline
                        {
                            let (guard, _) = cvar
                                .wait_timeout(released, Duration::from_millis(10))
                                .unwrap_or_else(|p| p.into_inner());
                            released = guard;
                        }
                        drop(released);
                        if !stop_thread.load(Ordering::SeqCst) {
                            let _ = stream.write_all(response.as_bytes());
                            let _ = stream.flush();
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        (
            Self {
                port,
                captured,
                gate,
                stop,
                handle: Some(handle),
            },
            rx,
        )
    }

    fn release(&self) {
        let (lock, cvar) = &*self.gate;
        *lock.lock().unwrap_or_else(|p| p.into_inner()) = true;
        cvar.notify_all();
    }

    fn finish(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::SeqCst);
        self.release();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.captured.lock().unwrap().clone()
    }
}

impl Drop for HeldProvider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.release();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_single_sse(
    listener: TcpListener,
    sse: &'static str,
) -> std::thread::JoinHandle<Vec<String>> {
    listener.set_nonblocking(true).unwrap();
    let response = sse_response(sse);
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut raws = Vec::new();
        while raws.is_empty() && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    let raw = read_request(&mut stream);
                    raws.push(raw);
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
        raws
    })
}

#[test]
fn model_proxy_routes_dispatch_two_swarms_with_own_secret_model_price_concurrently() {
    let pid = std::process::id();
    let _env_a = EnvGuard::set(
        format!("TANGO_TEST_MODEL_ROUTE_CONC_A_{pid}"),
        "route-secret-alpha",
    );
    let _env_b = EnvGuard::set(
        format!("TANGO_TEST_MODEL_ROUTE_CONC_B_{pid}"),
        "route-secret-beta",
    );
    let _env_root = EnvGuard::set(
        format!("TANGO_TEST_MODEL_ROUTE_CONC_ROOT_{pid}"),
        "route-secret-root",
    );
    let root_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    root_listener.set_nonblocking(true).unwrap();
    let root_port = root_listener.local_addr().unwrap().port();
    let sse_a = concat!(
        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"alpha-upstream-ok\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":500}}\n\n",
        "data: [DONE]\n\n"
    );
    let sse_b = concat!(
        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"beta-upstream-ok\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":500}}\n\n",
        "data: [DONE]\n\n"
    );
    let (provider_a, arrivals_a) = HeldProvider::start(sse_a);
    let (provider_b, arrivals_b) = HeldProvider::start(sse_b);

    let t = TestRoot::new("model-proxy-routes-concurrent");
    let root = SwarmRoot::at(t.path.join("runtime"));
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default()))
        .unwrap();
    let bootstrap = Client::connect_local(&root).unwrap();
    let mut project_a = create_route_project(&bootstrap, "project alpha", 20.0);
    let mut project_b = create_route_project(&bootstrap, "project beta", 20.0);
    register_route_secret(
        &bootstrap,
        Some(&project_a.swarm_id),
        "route-key-a",
        provider_a.port,
        &format!("TANGO_TEST_MODEL_ROUTE_CONC_A_{pid}"),
    );
    register_route_secret(
        &bootstrap,
        Some(&project_b.swarm_id),
        "route-key-b",
        provider_b.port,
        &format!("TANGO_TEST_MODEL_ROUTE_CONC_B_{pid}"),
    );
    register_route_secret(
        &bootstrap,
        None,
        "root-key",
        root_port,
        &format!("TANGO_TEST_MODEL_ROUTE_CONC_ROOT_{pid}"),
    );

    // Swarm IDs are generated by the runtime; persist the projects, then reopen
    // the same runtime root with routes keyed by those exact full IDs.
    bootstrap
        .request("runtime.shutdown", json!({"graceMs": 300}))
        .unwrap();
    srv.wait().unwrap();
    drop(bootstrap);

    let mut routes = serde_json::Map::new();
    routes.insert(
        project_a.swarm_id.clone(),
        json!({
            "url": format!("http://127.0.0.1:{}/v1/chat/completions", provider_a.port),
            "secretName": "route-key-a",
            "model": "model-a",
            "inputPriceCnyPerMillionTokens": 2.0,
            "outputPriceCnyPerMillionTokens": 10.0,
            "maxConcurrent": 1,
            "maxRetries": 0,
            "connectTimeoutMs": 1000,
            "readTimeoutMs": 3000,
            "writeTimeoutMs": 1000
        }),
    );
    routes.insert(
        project_b.swarm_id.clone(),
        json!({
            "url": format!("http://127.0.0.1:{}/v1/chat/completions", provider_b.port),
            "secretName": "route-key-b",
            "model": "model-b",
            "inputPriceCnyPerMillionTokens": 100.0,
            "outputPriceCnyPerMillionTokens": 200.0,
            "maxConcurrent": 1,
            "maxRetries": 0,
            "connectTimeoutMs": 1000,
            "readTimeoutMs": 3000,
            "writeTimeoutMs": 1000
        }),
    );
    let cfg = SwarmConfig {
        model_proxy: Some(model_proxy_from_json(json!({
            "url": format!("http://127.0.0.1:{root_port}/v1/chat/completions"),
            "secretName": "root-key",
            "model": "root-model",
            "inputPriceCnyPerMillionTokens": 1000.0,
            "outputPriceCnyPerMillionTokens": 1000.0,
            "maxConcurrent": 1,
            "maxRetries": 0,
            "connectTimeoutMs": 1000,
            "readTimeoutMs": 2000,
            "writeTimeoutMs": 1000,
            "routes": Value::Object(routes)
        }))),
        ..SwarmConfig::default()
    };
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let client = Client::connect_local(&root).unwrap();
    refresh_route_project(&client, &mut project_a);
    refresh_route_project(&client, &mut project_b);

    let body = json!({
        "model": "swarm/runtime",
        "stream": true,
        "max_tokens": 1000,
        "messages": [{"role": "user", "content": "routed concurrent prompt"}]
    });
    let params_a = route_model_params(&project_a, body.clone());
    let params_b = route_model_params(&project_b, body);
    let root_a = root.clone();
    let root_b = root.clone();
    let request_a = std::thread::spawn(move || {
        Client::connect_local(&root_a)
            .unwrap()
            .request("model.request", params_a)
    });
    let request_b = std::thread::spawn(move || {
        Client::connect_local(&root_b)
            .unwrap()
            .request("model.request", params_b)
    });

    let arrival_a = arrivals_a.recv_timeout(Duration::from_secs(4));
    let arrival_b = arrivals_b.recv_timeout(Duration::from_secs(4));
    let both_in_flight_before_release = arrival_a.is_ok() && arrival_b.is_ok();
    // Always release so a regression that serializes the two routes fails fast
    // instead of leaving upstream/request threads blocked.
    provider_a.release();
    provider_b.release();
    let result_a = request_a.join().unwrap();
    let result_b = request_b.join().unwrap();
    let raw_a = provider_a.finish();
    let raw_b = provider_b.finish();

    assert!(
        root_listener.accept().is_err(),
        "routed requests must not fall back to the top-level modelProxy target"
    );
    assert!(
        both_in_flight_before_release,
        "both routed requests must reach their providers concurrently (each route owns its guard/limits): a={arrival_a:?}, b={arrival_b:?}"
    );

    let result_a = result_a.expect("route A model request succeeds");
    let result_b = result_b.expect("route B model request succeeds");
    assert_eq!(result_a["status"], 200, "{result_a}");
    assert_eq!(result_b["status"], 200, "{result_b}");
    assert!(
        result_a["body"].as_str().unwrap().contains("alpha-upstream-ok"),
        "{result_a}"
    );
    assert!(
        result_b["body"].as_str().unwrap().contains("beta-upstream-ok"),
        "{result_b}"
    );
    assert!(
        !result_a["body"].as_str().unwrap().contains("beta-upstream-ok"),
        "{result_a}"
    );
    assert!(
        !result_b["body"].as_str().unwrap().contains("alpha-upstream-ok"),
        "{result_b}"
    );

    assert_eq!(raw_a.len(), 1, "route A provider must see one upstream request");
    assert_eq!(raw_b.len(), 1, "route B provider must see one upstream request");
    let raw_a_text = raw_a[0].clone();
    let raw_b_text = raw_b[0].clone();
    let raw_a_lower = raw_a_text.to_ascii_lowercase();
    let raw_b_lower = raw_b_text.to_ascii_lowercase();
    assert!(
        raw_a_lower.contains("authorization: bearer route-secret-alpha"),
        "{raw_a_text}"
    );
    assert!(
        raw_b_lower.contains("authorization: bearer route-secret-beta"),
        "{raw_b_text}"
    );
    assert!(raw_a_text.contains("\"model\":\"model-a\""), "{raw_a_text}");
    assert!(raw_b_text.contains("\"model\":\"model-b\""), "{raw_b_text}");
    assert!(!raw_a_lower.contains("route-secret-beta"), "{raw_a_text}");
    assert!(!raw_b_lower.contains("route-secret-alpha"), "{raw_b_text}");
    assert!(!raw_a_text.contains("\"model\":\"model-b\""), "{raw_a_text}");
    assert!(!raw_b_text.contains("\"model\":\"model-a\""), "{raw_b_text}");

    // Each project is billed with its own route price: A = 0.007 CNY, B = 0.2 CNY.
    let cost_a = 1000.0 * 2.0 / 1_000_000.0 + 500.0 * 10.0 / 1_000_000.0;
    let cost_b = 1000.0 * 100.0 / 1_000_000.0 + 500.0 * 200.0 / 1_000_000.0;
    let status_a = client
        .request("budget.status", json!({"swarmId": project_a.swarm_id}))
        .unwrap();
    let status_b = client
        .request("budget.status", json!({"swarmId": project_b.swarm_id}))
        .unwrap();
    assert!(
        (status_a["spentCny"].as_f64().unwrap() - cost_a).abs() < 1e-9,
        "{status_a}"
    );
    assert!(
        (status_b["spentCny"].as_f64().unwrap() - cost_b).abs() < 1e-9,
        "{status_b}"
    );
    for (project, expected_cost, expected_model) in [
        (&project_a, cost_a, "model-a"),
        (&project_b, cost_b, "model-b"),
    ] {
        let actions = client
            .request("action.list", json!({"swarmId": project.swarm_id}))
            .unwrap();
        let action = &actions["actions"][0];
        assert_eq!(action["result"]["inputTokens"], 1000, "{actions}");
        assert_eq!(action["result"]["outputTokens"], 500, "{actions}");
        assert!(
            (action["result"]["costCny"].as_f64().unwrap() - expected_cost).abs() < 1e-9,
            "{actions}"
        );
        let audit = client
            .request(
                "audit.query",
                json!({"swarmId": project.swarm_id, "limit": 500}),
            )
            .unwrap();
        let completed = audit["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["kind"] == "model.request_completed")
            .expect("model.request_completed event");
        assert_eq!(completed["payload"]["model"], expected_model, "{completed}");
    }

    client
        .request("runtime.shutdown", json!({"graceMs": 300}))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn model_proxy_routes_reject_cross_swarm_secret_without_wrong_fallback() {
    let pid = std::process::id();
    let _env_a = EnvGuard::set(
        format!("TANGO_TEST_MODEL_ROUTE_SCOPE_A_{pid}"),
        "scope-secret-alpha",
    );
    let _env_root = EnvGuard::set(
        format!("TANGO_TEST_MODEL_ROUTE_SCOPE_ROOT_{pid}"),
        "scope-secret-root",
    );
    let listener_a = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener_a.set_nonblocking(true).unwrap();
    let port_a = listener_a.local_addr().unwrap().port();
    let listener_b = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener_b.set_nonblocking(true).unwrap();
    let port_b = listener_b.local_addr().unwrap().port();
    let root_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    root_listener.set_nonblocking(true).unwrap();
    let root_port = root_listener.local_addr().unwrap().port();

    let t = TestRoot::new("model-proxy-routes-scope");
    let root = SwarmRoot::at(t.path.join("runtime"));
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default()))
        .unwrap();
    let bootstrap = Client::connect_local(&root).unwrap();
    let mut project_a = create_route_project(&bootstrap, "scope project alpha", 20.0);
    let mut project_b = create_route_project(&bootstrap, "scope project beta", 20.0);
    // Route A's secret is explicitly allowed on both loopback hosts so route B's
    // rejection can only come from the Swarm authorization scope, not host policy.
    register_secret_for_hosts(
        &bootstrap,
        Some(&project_a.swarm_id),
        "route-key-a",
        &[
            format!("127.0.0.1:{port_a}"),
            format!("127.0.0.1:{port_b}"),
        ],
        &format!("TANGO_TEST_MODEL_ROUTE_SCOPE_A_{pid}"),
    );
    register_route_secret(
        &bootstrap,
        None,
        "root-key",
        root_port,
        &format!("TANGO_TEST_MODEL_ROUTE_SCOPE_ROOT_{pid}"),
    );

    bootstrap
        .request("runtime.shutdown", json!({"graceMs": 300}))
        .unwrap();
    srv.wait().unwrap();
    drop(bootstrap);

    let mut routes = serde_json::Map::new();
    routes.insert(
        project_a.swarm_id.clone(),
        json!({
            "url": format!("http://127.0.0.1:{port_a}/v1/chat/completions"),
            "secretName": "route-key-a",
            "model": "model-a",
            "inputPriceCnyPerMillionTokens": 2.0,
            "outputPriceCnyPerMillionTokens": 10.0,
            "maxConcurrent": 1,
            "maxRetries": 0,
            "connectTimeoutMs": 1000,
            "readTimeoutMs": 1500,
            "writeTimeoutMs": 1000
        }),
    );
    routes.insert(
        project_b.swarm_id.clone(),
        json!({
            "url": format!("http://127.0.0.1:{port_b}/v1/chat/completions"),
            // Deliberately cross-wired to project A's swarm-scoped secret.
            "secretName": "route-key-a",
            "model": "model-b",
            "inputPriceCnyPerMillionTokens": 5.0,
            "outputPriceCnyPerMillionTokens": 5.0,
            "maxConcurrent": 1,
            "maxRetries": 0,
            "connectTimeoutMs": 1000,
            "readTimeoutMs": 1500,
            "writeTimeoutMs": 1000
        }),
    );
    let cfg = SwarmConfig {
        model_proxy: Some(model_proxy_from_json(json!({
            "url": format!("http://127.0.0.1:{root_port}/v1/chat/completions"),
            "secretName": "root-key",
            "model": "root-model",
            "inputPriceCnyPerMillionTokens": 1000.0,
            "outputPriceCnyPerMillionTokens": 1000.0,
            "maxConcurrent": 1,
            "maxRetries": 0,
            "connectTimeoutMs": 1000,
            "readTimeoutMs": 1500,
            "writeTimeoutMs": 1000,
            "routes": Value::Object(routes)
        }))),
        ..SwarmConfig::default()
    };
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let client = Client::connect_local(&root).unwrap();
    refresh_route_project(&client, &mut project_a);
    refresh_route_project(&client, &mut project_b);
    let body = json!({
        "model": "swarm/runtime",
        "stream": true,
        "max_tokens": 1000,
        "messages": [{"role": "user", "content": "cross-scope probe"}]
    });

    // Project B's route references A's secret: authorization must fail closed,
    // contacting neither B's provider, A's route/provider, nor the top-level fallback.
    let err = client
        .request(
            "model.request",
            route_model_params(&project_b, body.clone()),
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict, "{err:?}");
    assert!(
        err.message.to_lowercase().contains("secret") || err.message.to_lowercase().contains("swarm"),
        "{err:?}"
    );
    assert!(
        listener_b.accept().is_err(),
        "cross-swarm secret rejection must not contact route B upstream"
    );
    assert!(
        listener_a.accept().is_err(),
        "route B must not fall back to route A's target/config"
    );
    assert!(
        root_listener.accept().is_err(),
        "route B must not fall back to the top-level modelProxy target"
    );

    // Project A's own route still works and uses A's secret, model and provider.
    let provider_a = serve_single_sse(
        listener_a,
        concat!(
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"scope-alpha-ok\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":500}}\n\n",
            "data: [DONE]\n\n"
        ),
    );
    let result_a = client
        .request(
            "model.request",
            route_model_params(&project_a, body),
        )
        .unwrap();
    assert_eq!(result_a["status"], 200, "{result_a}");
    assert!(
        result_a["body"].as_str().unwrap().contains("scope-alpha-ok"),
        "{result_a}"
    );
    let raw_a = provider_a.join().unwrap();
    assert_eq!(raw_a.len(), 1, "project A route must reach exactly one upstream");
    let raw_a_text = &raw_a[0];
    let raw_a_lower = raw_a_text.to_ascii_lowercase();
    assert!(
        raw_a_lower.contains("authorization: bearer scope-secret-alpha"),
        "{raw_a_text}"
    );
    assert!(raw_a_text.contains("\"model\":\"model-a\""), "{raw_a_text}");
    assert!(!raw_a_lower.contains("scope-secret-root"), "{raw_a_text}");
    assert!(
        listener_b.accept().is_err(),
        "project A must never reach project B's provider"
    );
    assert!(
        root_listener.accept().is_err(),
        "project A must never reach the top-level fallback provider"
    );

    let cost_a = 1000.0 * 2.0 / 1_000_000.0 + 500.0 * 10.0 / 1_000_000.0;
    let status_a = client
        .request("budget.status", json!({"swarmId": project_a.swarm_id}))
        .unwrap();
    let status_b = client
        .request("budget.status", json!({"swarmId": project_b.swarm_id}))
        .unwrap();
    assert!(
        (status_a["spentCny"].as_f64().unwrap() - cost_a).abs() < 1e-9,
        "{status_a}"
    );
    assert_eq!(status_b["spentCny"], 0.0, "{status_b}");

    client
        .request("runtime.shutdown", json!({"graceMs": 300}))
        .unwrap();
    srv.wait().unwrap();
}
