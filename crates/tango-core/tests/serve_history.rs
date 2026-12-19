//! End to end, Anthropic route: a session whose history the API rejects is repaired in the
//! request. A turn stopped mid-call (Ctrl+C, a steer, a quit) saves a `tool_use` with no
//! `tool_result`; a rewind or a compaction cuts the other way and leaves a `tool_result` whose
//! call is gone. Sent as saved, the API refuses every later request in that session — the
//! session looks broken rather than its history. This is the regression test for that: the
//! session file is written broken on purpose, and the request that reaches the endpoint must
//! be one the API accepts.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

/// An Anthropic-compatible endpoint. Every request body is kept, so the test can read what the
/// model was sent; the answer is one streamed text block.

/// `env_clear()` keeps a test's child from picking up the developer's settings, but Windows
/// needs a few of its own back: without `SystemRoot` the serve child cannot even open a socket
/// (WSAEPROVIDERFAILEDINIT, os error 10106), and without its `PATH` PowerShell cannot start.
#[cfg_attr(not(windows), allow(unused_variables))]
fn platform_env(cmd: &mut Command) {
    #[cfg(windows)]
    for key in ["SystemRoot", "PATH", "TEMP", "USERPROFILE"] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
}

fn fake_anthropic(bodies: Arc<Mutex<Vec<Value>>>) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let Ok(mut s) = s else { break };
            let bodies = bodies.clone();
            std::thread::spawn(move || {
                let mut req = Vec::new();
                let mut buf = [0u8; 65536];
                let body = loop {
                    let Ok(k) = s.read(&mut buf) else { return };
                    if k == 0 {
                        return;
                    }
                    req.extend_from_slice(&buf[..k]);
                    let t = String::from_utf8_lossy(&req).into_owned();
                    let Some(head) = t.find("\r\n\r\n") else { continue };
                    let len = t[..head]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if req.len() - head - 4 >= len {
                        break serde_json::from_slice::<Value>(&req[head + 4..]).unwrap_or(Value::Null);
                    }
                };
                bodies.lock().unwrap().push(body);
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                );
                for ev in [
                    json!({"type":"message_start","message":{"usage":{"input_tokens":5,"output_tokens":1}}}),
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"repaired"}}),
                    json!({"type":"content_block_stop","index":0}),
                    json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}),
                    json!({"type":"message_stop"}),
                ] {
                    if write!(s, "event: {}\ndata: {ev}\n\n", ev["type"].as_str().unwrap()).is_err() {
                        return;
                    }
                }
                let _ = s.write_all(b"");
            });
        }
    });
    format!("http://{addr}/v1")
}

const SESSION: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

/// A session as a stopped turn leaves it: a `tool_call` with no result, and a `tool_result`
/// whose call a rewind removed. Both are what the API refuses.
fn write_broken_session(home: &std::path::Path) {
    let dir = home.join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let lines = [
        json!({"kind": "meta", "id": SESSION, "cwd": home.to_string_lossy(), "model": "mock/mock"}),
        json!({"kind": "message", "message": {"role": "user",
            "content": [{"type": "text", "text": "list the files"}]}}),
        json!({"kind": "message", "message": {"role": "assistant",
            "content": [{"type": "tool_call", "id": "toolu_STOPPED", "name": "bash",
                         "input": {"command": "ls"}}]}}),
        json!({"kind": "message", "message": {"role": "user",
            "content": [{"type": "tool_result", "toolCallId": "toolu_GONE",
                         "content": [{"type": "text", "text": "left behind by a rewind"}]}]}}),
    ];
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(dir.join(format!("{SESSION}.jsonl")), text).unwrap();
}

#[test]
fn a_history_the_api_would_reject_is_repaired_before_it_is_sent() {
    let home = std::env::temp_dir().join(format!("tango-history-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let model = json!([{"id": "mock/mock", "provider": "mock", "model": "mock",
        "api": "anthropic-messages", "baseUrl": fake_anthropic(bodies.clone()),
        "apiKey": "k", "contextWindow": 128000, "maxTokens": 4096, "retries": 0}]);
    std::fs::write(home.join("models.json"), model.to_string()).unwrap();
    let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false,
        "snapshotAsk": false, "language": "en", "mcpServers": {}, "hooks": {}});
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();
    write_broken_session(&home);

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tango-serve"));
    cmd.arg("--cwd")
        .arg(&home)
        .args(["-m", "mock/mock", "-r", SESSION])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home)
        .env("TANGO_HOME", &home)
        .env("TANGO_MODE", "auto")
        .env_remove("TANGO_RESUME")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    platform_env(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str(&line) {
                let _ = tx.send(v);
            }
        }
    });
    let wait = |is: &dyn Fn(&Value) -> bool, what: &str| loop {
        let v = rx
            .recv_timeout(Duration::from_secs(20))
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
        if is(&v) {
            return v;
        }
    };
    let hello = wait(&|v| v["type"] == "hello", "hello");
    assert_eq!(hello["sessionId"], SESSION, "the broken session was resumed: {hello}");

    writeln!(stdin, "{}", json!({"id": 1, "cmd": "prompt", "text": "continue"})).unwrap();
    let done = wait(&|v| v["type"] == "result" && v["id"] == 1, "the prompt's result");
    assert_eq!(done["ok"], true, "the repaired request went through: {done}");
    assert_eq!(done["data"]["stopReason"], "stop", "{done}");

    let sent = bodies.lock().unwrap().last().cloned().unwrap();
    let msgs = sent["messages"].as_array().unwrap();
    // every tool_use has its result in the message right after it, and every result a call
    for (i, m) in msgs.iter().enumerate() {
        let calls: Vec<&str> = m["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["type"] == "tool_use")
            .map(|b| b["id"].as_str().unwrap_or(""))
            .collect();
        let results: Vec<&str> = msgs
            .get(i + 1)
            .and_then(|n| n["content"].as_array())
            .map(|c| {
                c.iter()
                    .filter(|b| b["type"] == "tool_result")
                    .map(|b| b["tool_use_id"].as_str().unwrap_or(""))
                    .collect()
            })
            .unwrap_or_default();
        if m["role"] == "assistant" {
            for id in &calls {
                assert!(
                    results.contains(id),
                    "tool_use {id} has no tool_result after it: {msgs:?}"
                );
            }
        }
        for b in m["content"].as_array().unwrap() {
            if b["type"] != "tool_result" {
                continue;
            }
            let id = b["tool_use_id"].as_str().unwrap_or("");
            let prior: Vec<&str> = if i == 0 {
                Vec::new()
            } else {
                msgs[i - 1]["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|x| x["type"] == "tool_use")
                    .map(|x| x["id"].as_str().unwrap_or(""))
                    .collect()
            };
            assert!(
                prior.contains(&id),
                "tool_result {id} answers nothing in the message before it: {msgs:?}"
            );
        }
    }
    // roles alternate, one role per message
    for w in msgs.windows(2) {
        assert_ne!(w[0]["role"], w[1]["role"], "adjacent messages share a role: {msgs:?}");
    }
    assert_eq!(msgs[0]["role"], "user", "{msgs:?}");
    // the stopped call is answered as never having run; the orphan is gone
    let flat = sent.to_string();
    assert!(flat.contains("toolu_STOPPED"), "the stopped call is still in the history");
    assert!(
        flat.contains("interrupted before this tool ran"),
        "the stopped call is answered as interrupted: {flat}"
    );
    assert!(!flat.contains("toolu_GONE"), "the orphan result is dropped: {flat}");

    writeln!(stdin, "{}", json!({"id": 2, "cmd": "shutdown"})).unwrap();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&home);
}

/// An old assistant text block may still carry inline `<thinking>…</thinking>` reasoning written
/// before the stream fold split it out. The history and transcript views must not show the tag:
/// the reasoning becomes its own thinking item and the answer stays clean.
#[test]
fn history_and_transcript_split_old_inline_think_tags() {
    let home = std::env::temp_dir().join(format!("tango-history-think-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    let model = json!([{"id": "mock/mock", "provider": "mock", "model": "mock",
        "api": "anthropic-messages", "baseUrl": format!("http://127.0.0.1:9/v1"),
        "apiKey": "k", "contextWindow": 128000, "maxTokens": 4096, "retries": 0}]);
    std::fs::write(home.join("models.json"), model.to_string()).unwrap();
    let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false,
        "snapshotAsk": false, "language": "en", "mcpServers": {}, "hooks": {}});
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();
    let lines = [
        json!({"kind": "meta", "id": SESSION, "cwd": home.to_string_lossy(), "model": "mock/mock"}),
        json!({"kind": "message", "message": {"role": "user",
            "content": [{"type": "text", "text": "做"}]}}),
        json!({"kind": "message", "message": {"role": "assistant",
            "content": [{"type": "text", "text": "answer\n<thinking>secret reasoning"}]}}),
    ];
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(home.join("sessions").join(format!("{SESSION}.jsonl")), text).unwrap();

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tango-serve"));
    cmd.arg("--cwd")
        .arg(&home)
        .args(["-m", "mock/mock", "-r", SESSION])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home)
        .env("TANGO_HOME", &home)
        .env("TANGO_MODE", "auto")
        .env_remove("TANGO_RESUME")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    platform_env(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str(&line) {
                let _ = tx.send(v);
            }
        }
    });
    let wait = |is: &dyn Fn(&Value) -> bool, what: &str| loop {
        let v = rx
            .recv_timeout(Duration::from_secs(20))
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
        if is(&v) {
            return v;
        }
    };
    let _hello = wait(&|v| v["type"] == "hello", "hello");

    writeln!(stdin, "{}", json!({"id": 1, "cmd": "history", "limit": 100})).unwrap();
    let h = wait(&|v| v["type"] == "result" && v["id"] == 1, "history");
    assert_eq!(h["ok"], true, "{h}");
    let items = h["data"]["items"].as_array().unwrap();
    assert!(
        items
            .iter()
            .any(|i| i["kind"] == "thinking" && i["text"] == "secret reasoning"),
        "the reasoning becomes a thinking item: {items:?}"
    );
    assert!(
        items.iter().any(|i| i["kind"] == "assistant"
            && i["text"].as_str().unwrap_or("").trim() == "answer"),
        "the answer stays clean: {items:?}"
    );
    assert!(
        !items.iter().any(|i| i.to_string().contains("<thinking>")),
        "the tags must never reach the history view: {items:?}"
    );

    writeln!(stdin, "{}", json!({"id": 2, "cmd": "transcript"})).unwrap();
    let t = wait(&|v| v["type"] == "result" && v["id"] == 2, "transcript");
    assert_eq!(t["ok"], true, "{t}");
    let body = t["data"]["text"].as_str().unwrap_or("");
    assert!(body.contains("(thinking): secret reasoning"), "{body}");
    assert!(body.contains("assistant: answer"), "{body}");
    assert!(!body.contains("<thinking>"), "the transcript hides the tag: {body}");

    writeln!(stdin, "{}", json!({"id": 3, "cmd": "shutdown"})).unwrap();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&home);
}
