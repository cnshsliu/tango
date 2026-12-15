//! Regression: task workers inherit the parent's resolved round cap (--max-tool-rounds /
//! maxTurns) instead of staying on Agent::new's default 64. Offline mock: with maxTurns 500 a
//! sub-agent worker crosses 64 rounds and finishes its report.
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

fn sse(s: &mut std::net::TcpStream, delta: Value, finish: &str) {
    let chunk = json!({"choices":[{"delta":delta,"finish_reason":finish}],
        "usage":{"prompt_tokens":1,"completion_tokens":1}});
    let data = format!("data: {chunk}\n\ndata: [DONE]\n\n");
    let _ = write!(s,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
        data.len());
}

#[test]
fn maxturns_child() {
    if std::env::var_os("TANGO_MAXTURNS_TEST").is_none() { return; }
    let mut args = vec!["--format", "json", "-m", "mock/fast", "start work"];
    if std::env::var_os("TANGO_TEST_LOW_CAP").is_some() {
        args.extend(["--max-tool-rounds", "3"]);
    }
    assert_eq!(tango_core::cli::run(args.into_iter().map(String::from).collect(), None), 0);
}

#[test]
fn subagent_worker_crosses_default_64_with_max_turns_500() {
    check_worker(false);
}

#[test]
fn lower_cli_override_caps_worker_even_with_max_turns_500() {
    check_worker(true);
}

#[test]
fn absent_or_invalid_limits_keep_the_default() {
    for cfg in [json!({}), json!({"maxTurns":0}), json!({"maxTurns":501})] {
        assert_eq!(tango_core::host::resolve_max_turns(None, &cfg), 64);
    }
}

fn check_worker(low_cap: bool) {
    let dir = std::env::temp_dir().join(format!("tango-maxturns-{}-{low_cap}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let models = [json!({"id":"mock/fast","provider":"mock","model":"fast","api":"openai-completions",
        "apiKey":"k","baseUrl":url,"retries":0,"cost":{"input":1000,"output":1000}})];
    // 500 is the max accepted cap; the child must be able to run more than 64 tool rounds.
    let cfg = json!({"groups":{"fast":["mock/fast"]},
        "subAgents":[{"name":"worker","model":"mock/fast","readonly":false}],
        "maxTurns":500});
    for (file, data) in [("models.json", json!(models)), ("config.json", cfg)] {
        std::fs::write(dir.join(file), data.to_string()).unwrap();
    }
    let child_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cc = child_calls.clone();
    std::thread::spawn(move || {
        let mut parent_first = true;
        for socket in listener.incoming() {
            let mut s = socket.unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let body = read_body(&mut s);
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let is_child = messages.iter().any(|m| m["role"] == "user" && m["content"].to_string().contains("child-marker"));
            if is_child {
                let n = cc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n < 66 {
                    let args = json!({"path":format!("no-such-markdown-file-{n}.md")}).to_string();
                    let call = json!({"tool_calls":[{"index":0,"id":format!("c{n}"),"type":"function",
                        "function":{"name":"read","arguments":args}}]});
                    sse(&mut s, call, "tool_calls");
                } else {
                    sse(&mut s, json!({"content":"child-done-66"}), "stop");
                }
            } else if parent_first {
                parent_first = false;
                let args = json!({"agent":"worker","description":"long loop",
                    "prompt":"child-marker do 66 rounds","background":false}).to_string();
                let call = json!({"tool_calls":[{"index":0,"id":"t1","type":"function",
                    "function":{"name":"task","arguments":args}}]});
                sse(&mut s, call, "tool_calls");
            } else {
                let received = messages.iter().any(|m| m["role"] == "tool"
                    && m["content"].to_string().contains("child-done-66"));
                let text = if received { "parent-consumed-66" } else { "missing-child-report" };
                sse(&mut s, json!({"content":text}), "stop");
            }
        }
    });
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.env_clear().env("HOME", &dir).env("TANGO_HOME", &dir).env("TANGO_MAXTURNS_TEST", "1")
        .env("NO_PROXY", "127.0.0.1,localhost").current_dir(&dir);
    for key in ["PATH", "SystemRoot", "TEMP", "USERPROFILE"] {
        if let Some(v) = std::env::var_os(key) { cmd.env(key, v); }
    }
    if low_cap { cmd.env("TANGO_TEST_LOW_CAP", "1"); }
    let out = cmd.args(["--exact", "maxturns_child", "--nocapture"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let frames: Vec<Value> = stdout.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let calls = child_calls.load(std::sync::atomic::Ordering::SeqCst);
    if low_cap {
        assert!(out.status.success(), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(calls, 3, "CLI cap must override maxTurns: {stdout}");
    } else {
        assert!(out.status.success() && frames.iter().any(|v| v["text"] == "parent-consumed-66"), "calls {calls}: {stdout}\n{}", String::from_utf8_lossy(&out.stderr));
        assert!(calls >= 67, "child made only {calls} calls; stdout: {stdout} stderr: {}", String::from_utf8_lossy(&out.stderr));
    }
    let _ = std::fs::remove_dir_all(dir);
}
