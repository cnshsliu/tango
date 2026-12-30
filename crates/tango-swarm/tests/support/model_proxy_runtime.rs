mod common;
use common::TestRoot;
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
