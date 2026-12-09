//! End to end: Steer. A steered message stops the running prompt at once; the prompt runs again
//! with the message after it, as one prompt, and the stopped attempt leaves the conversation.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// An OpenAI-compatible endpoint. A request whose last user message says "slow" waits 4s (the
/// turn to steer); every request body is kept so the test can read what the model was sent.
fn fake_model(bodies: Arc<Mutex<Vec<Value>>>) -> String {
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
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                        .unwrap_or(0);
                    if req.len() - head - 4 >= len {
                        break serde_json::from_slice::<Value>(&req[head + 4..]).unwrap_or(Value::Null);
                    }
                };
                let last_user = body["messages"].as_array().and_then(|m| m.iter().rev().find(|m| m["role"] == "user")).map(|m| m["content"].to_string()).unwrap_or_default();
                bodies.lock().unwrap().push(body);
                let slow = last_user.contains("slow") && !last_user.contains("补充");
                // headers at once, then the answer: a slow one streams a piece every 200ms for 4s
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n");
                if slow {
                    for _ in 0..20 {
                        let piece = json!({"choices": [{"delta": {"content": "old answer "}}]});
                        if write!(s, "data: {piece}\n\n").is_err() {
                            return;
                        }
                        let _ = s.flush();
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
                let end = json!({"choices": [{"delta": {"content": "new answer"}, "finish_reason": "stop"}]});
                let _ = write!(s, "data: {end}\n\ndata: [DONE]\n\n");
            });
        }
    });
    format!("http://{addr}/v1")
}

#[test]
fn steer_stops_the_running_prompt_and_reruns_it_with_the_message_after_it() {
    let home = std::env::temp_dir().join(format!("tango-steer-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let model = json!([{"id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
        "baseUrl": fake_model(bodies.clone()), "apiKey": "k", "contextWindow": 128000, "retries": 0}]);
    std::fs::write(home.join("models.json"), model.to_string()).unwrap();
    let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false, "snapshotAsk": false,
        "language": "en", "mcpServers": {}, "hooks": {}});
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tango-serve"))
        .arg("--cwd").arg(&home).args(["-m", "mock/mock"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin").env("HOME", &home).env("TANGO_HOME", &home)
        .env("TANGO_MODE", "auto").env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().unwrap();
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
        let v = rx.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| panic!("timed out waiting for {what}"));
        if is(&v) {
            return v;
        }
    };
    wait(&|v| v["type"] == "hello", "hello");
    writeln!(stdin, "{}", json!({"id": 1, "cmd": "prompt", "text": "slow: write the report"})).unwrap();
    std::thread::sleep(Duration::from_millis(600)); // the model is on it
    let t = Instant::now();
    writeln!(stdin, "{}", json!({"id": 2, "cmd": "steer", "text": "in English please"})).unwrap();
    let r = wait(&|v| v["type"] == "result" && v["id"] == 2, "the steer reply");
    assert_eq!(r["data"]["steered"], true, "{r}");
    let steered = wait(&|v| v["type"] == "steered", "the steered frame");
    assert!(t.elapsed() < Duration::from_secs(2), "the running turn stopped at once: {:?}", t.elapsed());
    assert_eq!(steered["text"], "slow: write the report\n\n（补充）in English please");
    let done = wait(&|v| v["type"] == "result" && v["id"] == 1, "the prompt's own result");
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(done["data"]["stopReason"], "stop", "it finished, not aborted: {done}");
    // the rerun saw one prompt — the original with the steer after it — and no trace of the
    // stopped attempt
    let last = bodies.lock().unwrap().last().cloned().unwrap();
    let users: Vec<String> = last["messages"].as_array().unwrap().iter()
        .filter(|m| m["role"] == "user").map(|m| m["content"].to_string()).collect();
    assert_eq!(users.len(), 1, "one user message: {users:?}");
    assert!(users[0].contains("write the report") && users[0].contains("in English please"), "{users:?}");
    assert!(!last.to_string().contains("old answer"), "the stopped attempt is gone");
    // no turn running: a steer is refused, and the client sends the words as a prompt instead
    writeln!(stdin, "{}", json!({"id": 3, "cmd": "steer", "text": "late"})).unwrap();
    let r = wait(&|v| v["type"] == "result" && v["id"] == 3, "the late steer");
    assert_eq!(r["data"]["steered"], false, "{r}");
    writeln!(stdin, "{}", json!({"id": 4, "cmd": "shutdown"})).unwrap();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&home);
}
