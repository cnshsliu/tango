//! The schema check: every line the adapter emits is read back by the protocol's own types.
//!
//! This is the suite's second layer (the plan's "schema 一致性"): our hand-written wire types
//! could drift from the schema by a field name or a discriminant and still look right in the
//! golden tests, which compare against themselves. Here the official crate does the reading, so
//! "it went out" and "it is ACP" are the same sentence.
#![cfg(test)]
use agent_client_protocol_schema::v1 as schema;
use serde_json::Value;
use tango_acp::{Adapter, Intent};

/// Everything one scripted session sends the client, in order.
fn scripted_session() -> Vec<String> {
    let mut a = Adapter::new();
    let mut out = Vec::new();
    let mut take = |intents: Vec<Intent>| {
        for i in intents {
            if let Intent::ToClient(line) = i {
                out.push(line);
            }
        }
    };
    take(a.on_client(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}}"#,
    ));
    take(a.on_client(r#"{"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/w","mcpServers":[]}}"#));
    take(a.on_frame(&tango_client::frame::Frame::from_json(serde_json::json!({
        "type": "hello", "sessionId": "s1", "model": "m", "mode": "confirm", "cwd": "/w",
    }))));
    take(a.on_client(
        r#"{"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"s1","prompt":[{"type":"text","text":"run it"}]}}"#,
    ));
    for frame in [
        serde_json::json!({"type": "stream", "event": {"type": "thinking", "delta": "hmm"}}),
        serde_json::json!({"type": "stream", "event": {"type": "text", "delta": "ok"}}),
        serde_json::json!({"type": "stream", "event": {"type": "tool_call_start", "id": "c1", "name": "bash"}}),
        serde_json::json!({"type": "stream", "event": {"type": "tool_call_delta", "id": "c1", "delta": "{\"command\":\"ls\"}"}}),
        serde_json::json!({"type": "tool_result", "call": {"id": "c1", "name": "bash", "input": {"command": "ls"}}, "isError": false, "output": "a"}),
        serde_json::json!({"type": "permission_request", "request": 7, "call": {"id": "c2", "name": "bash", "input": {"command": "rm x"}}, "reason": "r", "brief": "b", "rules": ["bash(rm)"]}),
        serde_json::json!({"type": "turn_end", "totalCostUsd": 0.1, "contextTokens": 5, "contextWindow": 9}),
        serde_json::json!({"type": "retry", "attempt": 1, "max": 2, "reason": "HTTP 503"}),
    ] {
        take(a.on_frame(&tango_client::frame::Frame::from_json(frame)));
    }
    take(a.on_result(tango_acp::Pending::Prompt { acp_id: serde_json::json!(3) }, 1, true, serde_json::json!({"stopReason": "stop"}), None));
    take(a.on_result(tango_acp::Pending::Compact { acp_id: serde_json::json!(4) }, 2, true, serde_json::json!({"contextTokens": 1, "contextWindow": 9}), None));

    // a load: the replay and its answer
    take(a.on_client(r#"{"jsonrpc":"2.0","id":5,"method":"session/load","params":{"sessionId":"old","cwd":"/w"}}"#));
    take(a.on_frame(&tango_client::frame::Frame::from_json(serde_json::json!({
        "type": "hello", "sessionId": "old", "model": "m", "mode": "auto", "cwd": "/w",
    }))));
    take(a.on_history(&serde_json::json!({"items": [
        {"kind": "user", "text": "u"},
        {"kind": "assistant", "text": "a"},
        {"kind": "tool", "name": "read", "input": {"path": "/w/a.rs"}, "isError": true, "output": "no"}
    ]})));
    out
}

#[test]
fn every_line_the_adapter_writes_is_read_back_by_the_protocols_own_types() {
    let lines = scripted_session();
    let mut seen_updates = 0;
    let mut seen_responses = 0;
    for line in &lines {
        let v: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("not JSON: {e}\n{line}"));
        if let Some(method) = v["method"].as_str() {
            match method {
                "session/update" => {
                    // the params of a session/update are a SessionNotification
                    let n: schema::SessionNotification = serde_json::from_value(v["params"].clone())
                        .unwrap_or_else(|e| panic!("not a SessionNotification: {e}\n{line}"));
                    let sid: &str = &n.session_id.0;
                    assert!(sid == "s1" || sid == "old", "{sid}");
                    match &n.update {
                        schema::SessionUpdate::AgentMessageChunk(c) => {
                            assert!(matches!(c.content, schema::ContentBlock::Text(_)));
                        }
                        schema::SessionUpdate::ToolCall(t) => {
                            assert!(t.title.len() > 0);
                            let _ = t.kind;
                            let _ = t.status;
                        }
                        schema::SessionUpdate::ToolCallUpdate(t) => {
                            let _ = &t.fields.status;
                        }
                        schema::SessionUpdate::UsageUpdate(u) => {
                            assert!(u.size > 0 || u.used > 0);
                        }
                        schema::SessionUpdate::AvailableCommandsUpdate(c) => {
                            assert_eq!(c.available_commands[0].name, "compact");
                        }
                        schema::SessionUpdate::CurrentModeUpdate(_) => {}
                        schema::SessionUpdate::UserMessageChunk(_) => {}
                        schema::SessionUpdate::AgentThoughtChunk(_) => {}
                        other => panic!("unexpected update {other:?}\n{line}"),
                    }
                    seen_updates += 1;
                }
                "session/request_permission" => {
                    let r: schema::RequestPermissionRequest = serde_json::from_value(v["params"].clone())
                        .unwrap_or_else(|e| panic!("not a RequestPermissionRequest: {e}\n{line}"));
                    let opt: &str = &r.options[0].option_id.0;
                    assert_eq!(opt, "allow");
                    let _ = r.tool_call.fields.status;
                }
                // the adapter's own extension: not schema, ignored by clients that do not know it
                "_tango/event" => {}
                other => panic!("method this test does not know: {other}"),
            }
            continue;
        }
        // a response: which struct it is follows from the id the request came with
        let id = v["id"].as_u64().unwrap();
        let result = v["result"].clone();
        assert!(v["error"].is_null(), "the scripted session has no failures: {line}");
        match id {
            1 => {
                let _: schema::InitializeResponse = serde_json::from_value(result).unwrap_or_else(|e| panic!("{e}\n{line}"));
            }
            2 => {
                let r: schema::NewSessionResponse = serde_json::from_value(result).unwrap_or_else(|e| panic!("{e}\n{line}"));
                let sid: &str = &r.session_id.0;
                assert_eq!(sid, "s1");
            }
            3 | 4 => {
                let r: schema::PromptResponse = serde_json::from_value(result).unwrap_or_else(|e| panic!("{e}\n{line}"));
                assert_eq!(r.stop_reason, schema::StopReason::EndTurn);
            }
            5 => {
                let _: schema::LoadSessionResponse = serde_json::from_value(result).unwrap_or_else(|e| panic!("{e}\n{line}"));
            }
            other => panic!("unexpected response id {other}"),
        }
        seen_responses += 1;
    }
    assert_eq!(seen_updates, 13, "every update in the scripted session was read: {lines:#?}");
    assert_eq!(seen_responses, 5);
}

#[test]
fn the_responses_a_client_may_send_us_are_read_by_our_own_parser() {
    // the other direction: a permission answer written with the schema's types
    // built through the schema's own builders: the shape under test is the wire, not the API
    let answer = schema::RequestPermissionResponse::new(schema::RequestPermissionOutcome::Selected(
        schema::SelectedPermissionOutcome::new("allow"),
    ));
    let mut a = Adapter::new();
    a.on_client(r#"{"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":"/w"}}"#);
    a.on_frame(&tango_client::frame::Frame::from_json(serde_json::json!({
        "type": "hello", "sessionId": "s", "model": "m", "mode": "confirm", "cwd": "/w",
    })));
    let asks = a.on_frame(&tango_client::frame::Frame::from_json(serde_json::json!({
        "type": "permission_request", "request": 7, "call": {"id": "c", "name": "bash", "input": {}},
        "reason": "", "brief": "", "rules": []
    })));
    let our = asks
        .iter()
        .find_map(|i| match i {
            Intent::ToClient(l) => serde_json::from_str::<Value>(l)
                .ok()
                .and_then(|v| v["id"].as_str().map(String::from)),
            _ => None,
        })
        .unwrap();
    // the id the adapter chose, and the answer the schema's types produce for it
    let answer = serde_json::json!({"jsonrpc": "2.0", "id": our, "result": answer}).to_string();
    let out = a.on_client(&answer);
    assert!(out.iter().any(|i| matches!(i, Intent::Serve { name: "permission", .. })), "{out:?}");
}
