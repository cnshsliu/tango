//! A foreground sub-agent other than `reasoner` must not hold the parent turn forever either.
//! With `subagentTimeoutSeconds` the wedged child is cancelled, the parent receives a tool error
//! naming it and continues; a late report never reaches the parent.
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::process::Command;
use std::time::Duration;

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
fn general_task_timeout_child() {
    if std::env::var_os("TANGO_GENERAL_TIMEOUT_TEST").is_none() {
        return;
    }
    let args = ["--format", "json", "-m", "mock/fast", "run the task"];
    assert_eq!(tango_core::cli::run(args.map(String::from).to_vec(), None), 0);
}

#[test]
fn general_task_timeout_cancels_slow_subagent_and_parent_continues() {
    let dir = std::env::temp_dir().join(format!("tango-general-timeout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let models = [json!({"id":"mock/fast","provider":"mock","model":"fast","api":"openai-completions",
        "apiKey":"k","baseUrl":url,"retries":0,"cost":{"input":1000,"output":1000}})];
    let cfg = json!({"groups":{"fast":["mock/fast"]},
        "subagentTimeoutSeconds": 0.3, "maxTurns": 4});
    for (file, data) in [("models.json", json!(models)), ("config.json", cfg)] {
        std::fs::write(dir.join(file), data.to_string()).unwrap();
    }
    std::thread::spawn(move || {
        let mut parked: Option<std::net::TcpStream> = None;
        for (n, socket) in listener.incoming().enumerate() {
            let mut s = socket.unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let body = read_body(&mut s);
            match n {
                0 => {
                    let args = json!({"agent":"general","description":"slow task","prompt":"wait forever","background":false}).to_string();
                    sse(&mut s, json!({"tool_calls":[{"index":0,"id":"t1","type":"function","function":{"name":"task","arguments":args}}]}), "tool_calls", json!({"prompt_tokens":10,"completion_tokens":5}));
                }
                1 => {
                    parked = Some(s);
                }
                _ => {
                    let saw_timeout = body["messages"].as_array().unwrap().iter()
                        .any(|m| m["role"] == "tool" && m["content"].to_string().contains("did not report within"));
                    assert!(saw_timeout, "parent never saw the sub-agent timeout error");
                    sse(&mut s, json!({"content": "timeout-handled"}), "stop", json!({"prompt_tokens":15,"completion_tokens":3}));
                    drop(s);
                    if let Some(mut late) = parked.take() {
                        let chunk = json!({"choices":[{"delta":{"content":"late-report"},"finish_reason":"stop"}],"usage":{"prompt_tokens":20,"completion_tokens":10}});
                        let data = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                        let _ = write!(late, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}", data.len());
                        drop(late);
                    }
                    break;
                }
            }
        }
    });
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.env_clear()
        .env("HOME", &dir)
        .env("TANGO_HOME", &dir)
        .env("TANGO_GENERAL_TIMEOUT_TEST", "1")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .current_dir(&dir);
    for key in ["PATH", "SystemRoot", "TEMP", "USERPROFILE"] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    let out = cmd.args(["--exact", "general_task_timeout_child", "--nocapture"]).output().unwrap();
    let stdout_obj = String::from_utf8_lossy(&out.stdout);
    let mut stdout = stdout_obj.to_string();
    if !stdout_obj.contains('{') {
        stdout.push_str(&format!("CHILD STDERR: {}", String::from_utf8_lossy(&out.stderr)));
    }
    let frames: Vec<Value> = stdout.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    assert!(out.status.success(), "run failed: {stdout}");
    let tool = frames
        .iter()
        .find(|v| v["type"] == json!("tool_use") && v["name"] == json!("task"))
        .unwrap_or_else(|| panic!("no task tool_use frame: {frames:#?}\nfull stdout: {stdout}"));
    assert_eq!(tool["isError"], json!(true), "{tool:#?}");
    assert!(
        tool["output"].as_str().unwrap_or("").contains("did not report within"),
        "{tool:#?}"
    );
    assert!(
        frames.iter().any(|v| v["text"] == "timeout-handled"),
        "the parent continued after the timeout: {stdout}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The parent turn's remaining `waitGuard.turnMinutes` must cap a foreground sub-agent even
/// when `subagentTimeoutSeconds` is much larger. A tiny turn budget ends the wait promptly,
/// names the budget in the tool error, and stops the parent turn without another model call.
#[test]
fn parent_turn_deadline_cancels_a_foreground_subagent_before_its_own_timeout() {
    let dir = std::env::temp_dir().join(format!("tango-parent-deadline-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let models = [json!({"id":"mock/fast","provider":"mock","model":"fast","api":"openai-completions",
        "apiKey":"k","baseUrl":url,"retries":0,"cost":{"input":1000,"output":1000}})];
    let cfg = json!({"groups":{"fast":["mock/fast"]},
        "waitGuard": {"turnMinutes": 0.01},
        "subagentTimeoutSeconds": 30, "maxTurns": 4});
    for (file, data) in [("models.json", json!(models)), ("config.json", cfg)] {
        std::fs::write(dir.join(file), data.to_string()).unwrap();
    }
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        for (n, socket) in listener.incoming().enumerate() {
            let mut s = socket.unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let _body = read_body(&mut s);
            match n {
                0 => {
                    let args = json!({"agent":"general","description":"slow task","prompt":"wait forever","background":false}).to_string();
                    sse(&mut s, json!({"tool_calls":[{"index":0,"id":"t1","type":"function","function":{"name":"task","arguments":args}}]}), "tool_calls", json!({"prompt_tokens":10,"completion_tokens":5}));
                }
                _ => {
                    // Hold the child's request until the parent has already returned.
                    let _ = release_rx.recv_timeout(Duration::from_secs(10));
                    drop(s);
                    break;
                }
            }
        }
    });
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.env_clear()
        .env("HOME", &dir)
        .env("TANGO_HOME", &dir)
        .env("TANGO_GENERAL_TIMEOUT_TEST", "1")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .current_dir(&dir);
    for key in ["PATH", "SystemRoot", "TEMP", "USERPROFILE"] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    let t0 = std::time::Instant::now();
    let out = cmd.args(["--exact", "general_task_timeout_child", "--nocapture"]).output().unwrap();
    let took = t0.elapsed();
    let _ = release_tx.send(());
    let _ = server.join();
    let stdout_obj = String::from_utf8_lossy(&out.stdout);
    let mut stdout = stdout_obj.to_string();
    if !stdout_obj.contains('{') {
        stdout.push_str(&format!("CHILD STDERR: {}", String::from_utf8_lossy(&out.stderr)));
    }
    let frames: Vec<Value> = stdout.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    assert!(out.status.success(), "run failed: {stdout}");
    assert!(took < Duration::from_secs(5), "the tiny turn budget did not cut the wait: {took:?}");
    let tool = frames
        .iter()
        .find(|v| v["type"] == json!("tool_use") && v["name"] == json!("task"))
        .unwrap_or_else(|| panic!("no task tool_use frame: {frames:#?}\nfull stdout: {stdout}"));
    assert_eq!(tool["isError"], json!(true), "{tool:#?}");
    assert!(
        tool["output"].as_str().unwrap_or("").contains("time budget ran out"),
        "the tool error names the parent turn budget: {tool:#?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}
