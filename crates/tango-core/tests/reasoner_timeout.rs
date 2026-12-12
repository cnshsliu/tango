//! Test: a foreground reasoner that never reports within `reasonerTimeoutSeconds` is cancelled,
//! the parent turn continues with a tool error naming the timeout, and accounting charges only
//! the usage received by the deadline: the late finisher's own usage is never invented and never
//! double-charged (the waiting lane in `task_runner` is the single accounting owner; the detached
//! child charges nothing when it later winds down).
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::process::Command;
use std::time::Duration;

/// Read one HTTP request body off a connection.
fn read_body(s: &mut std::net::TcpStream) -> Value {
    let mut req = Vec::new();
    let mut buf = [0; 8192];
    loop {
        let n = s.read(&mut buf).unwrap();
        if n == 0 {
            panic!("connection closed before a full request");
        }
        req.extend_from_slice(&buf[..n]);
        let Some(i) = req.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
        let len: usize = String::from_utf8_lossy(&req[..i])
            .lines()
            .find_map(|l| l.to_lowercase().strip_prefix("content-length:")?.trim().parse().ok())
            .unwrap();
        if req.len() >= i + 4 + len {
            return serde_json::from_slice(&req[i + 4..i + 4 + len]).unwrap();
        }
    }
}

fn sse(s: &mut std::net::TcpStream, delta: Value, finish: &str, usage: Value) {
    let chunk = json!({"choices":[{"delta":delta,"finish_reason":finish}],"usage":usage});
    let data = format!("data: {chunk}\n\ndata: [DONE]\n\n");
    let _ = write!(
        s,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
        data.len()
    );
}

#[test]
fn reasoner_timeout_child() {
    if std::env::var_os("TANGO_REASONER_TIMEOUT_TEST").is_none() {
        return;
    }
    let args = ["--format", "json", "-m", "mock/fast", "run the task"];
    assert_eq!(tango_core::cli::run(args.map(String::from).to_vec(), None), 0);
}

#[test]
fn reasoner_timeout_cancels_slow_task_and_charges_only_received_usage() {
    let dir = std::env::temp_dir().join(format!("tango-reasoner-timeout-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let models = [json!({"id":"mock/fast","provider":"mock","model":"fast","api":"openai-completions",
        "apiKey":"k","baseUrl":url,"retries":0,"cost":{"input":1000,"output":1000}})];
    let cfg = json!({"groups":{"fast":["mock/fast"]},
        "subAgents":[{"name":"reasoner","model":"mock/fast","readonly":true}],
        "reasonerTimeoutSeconds": 0.3, "maxTurns": 4});
    for (file, data) in [("models.json", json!(models)), ("config.json", cfg)] {
        std::fs::write(dir.join(file), data.to_string()).unwrap();
    }
    // Mock server: one listener, three connections accepted strictly in order —
    //  1. the parent's first call ("run the task"): answers with the foreground reasoner
    //     request (10 in / 5 out);
    //  2. the reasoner's own call ("wait forever"): wedged — the socket is read, then held with
    //     no answer until the parent's final request (connection 3) has landed, then released
    //     with a late report (20 in / 10 out) that must never reach the totals;
    //  3. the parent's final call: asserts it already saw the timeout error and answers
    //     "timeout-handled" (15 in / 3 out).
    // No sleeps anywhere: the park ends exactly when connection 3 is read.
    std::thread::spawn(move || {
        let mut parked: Option<std::net::TcpStream> = None;
        for (n, socket) in listener.incoming().enumerate() {
            let mut s = socket.unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let body = read_body(&mut s);
            match n {
                0 => {
                    let args = json!({"agent":"reasoner","description":"slow task","prompt":"wait forever","background":false}).to_string();
                    sse(&mut s, json!({"tool_calls":[{"index":0,"id":"t1","type":"function","function":{"name":"task","arguments":args}}]}), "tool_calls", json!({"prompt_tokens":10,"completion_tokens":5}));
                }
                1 => {
                    // The wedged reasoner call: read it, then hold the socket without answering.
                    // It is released with a late report only after connection 3 has been read,
                    // proving the parent did not wait for it.
                    parked = Some(s);
                }
                _ => {
                    let saw_timeout = body["messages"].as_array().unwrap().iter()
                        .any(|m| m["role"] == "tool" && m["content"].to_string().contains("did not report within"));
                    assert!(saw_timeout, "parent never saw the timeout error");
                    sse(&mut s, json!({"content": "timeout-handled"}), "stop", json!({"prompt_tokens":15,"completion_tokens":3}));
                    drop(s);
                    // Only now release the parked reasoner call: its late report (20 in / 10
                    // out) must never reach the totals.
                    let mut late = parked.take().unwrap();
                    let chunk = json!({"choices":[{"delta":{"content":"late-report"},"finish_reason":"stop"}],"usage":{"prompt_tokens":20,"completion_tokens":10}});
                    let data = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                    let _ = write!(late, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}", data.len());
                    drop(late);
                    break;
                }
            }
        }
    });
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.env_clear().env("HOME", &dir).env("TANGO_HOME", &dir).env("TANGO_REASONER_TIMEOUT_TEST", "1")
        .env("NO_PROXY", "127.0.0.1,localhost").current_dir(&dir);
    for key in ["PATH", "SystemRoot", "TEMP", "USERPROFILE"] {
        if let Some(v) = std::env::var_os(key) { cmd.env(key, v); }
    }
    let out = cmd.args(["--exact", "reasoner_timeout_child", "--nocapture"]).output().unwrap();
    let stdout_obj = String::from_utf8_lossy(&out.stdout);
    let mut stdout = stdout_obj.to_string();
    if !stdout_obj.contains('{') {
        stdout.push_str(&format!("CHILD STDERR: {}", String::from_utf8_lossy(&out.stderr)));
    }
    let frames: Vec<Value> = stdout.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    // The parent continued after the timeout: the task tool result is an error naming it, and the
    // model saw the error and carried on.
    assert!(out.status.success(), "run failed: {stdout}");
    let tool = frames.iter().find(|v| v["type"] == json!("tool_use") && v["name"] == json!("task"));
    assert!(tool.is_some(), "no task tool_use frame, got frames: {frames:#?}\nfull stdout: {stdout}");
    let tool = tool.unwrap();
    assert_eq!(tool["isError"], json!(true), "{tool:#?}");
    assert!(tool["output"].as_str().unwrap().contains("did not report within"), "{tool:#?}");
    assert!(
        frames.iter().any(|v| v["text"] == "timeout-handled"),
        "expected parent to continue after timeout, got: {stdout}"
    );
    // Accounting: only usage received by the deadline counts. Parent turn 1 (10 in / 5 out) +
    // parent turn 2 (15 in / 3 out) = 25 input, 8 output, all on main; the late reasoner's
    // 20/10 never lands.
    let done = frames.iter().find(|v| v["type"] == json!("done")).expect("done frame");
    assert_eq!(done["usage"]["input"], 25, "{stdout}");
    assert_eq!(done["usage"]["output"], 8, "{stdout}");
    assert_eq!(done["mainUsage"]["input"], 25, "{stdout}");
    assert_eq!(done["mainUsage"]["output"], 8, "{stdout}");
    assert_eq!(done["subAgentUsage"]["input"], 0, "{stdout}");
    assert_eq!(done["subAgentUsage"]["output"], 0, "{stdout}");
    let _ = std::fs::remove_dir_all(dir);
}