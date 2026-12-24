//! End to end: a `?choice` answer sent with its question. The model receives the question and
//! the answer (but no option list), while the session keeps the answer's short display text.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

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
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if req.len() - head - 4 >= len {
                        break serde_json::from_slice::<Value>(&req[head + 4..])
                            .unwrap_or(Value::Null);
                    }
                };
                bodies.lock().unwrap().push(body);
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                );
                let end = json!({"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]});
                let _ = write!(s, "data: {end}\n\ndata: [DONE]\n\n");
            });
        }
    });
    format!("http://{addr}/v1")
}

#[cfg_attr(not(windows), allow(unused_variables))]
fn platform_env(cmd: &mut Command) {
    #[cfg(windows)]
    for key in ["SystemRoot", "PATH", "TEMP", "USERPROFILE"] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
}

#[test]
fn a_choice_answer_carries_its_question_to_the_model_and_keeps_display_for_history() {
    let home = std::env::temp_dir().join(format!("tango-choice-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let model = json!([{"id": "mock/mock", "provider": "mock", "model": "mock",
        "api": "openai-completions", "baseUrl": fake_model(bodies.clone()), "apiKey": "k",
        "contextWindow": 128000, "retries": 0}]);
    std::fs::write(home.join("models.json"), model.to_string()).unwrap();
    let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false,
        "snapshotAsk": false, "language": "en", "mcpServers": {}, "hooks": {}});
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tango-serve"));
    cmd.arg("--cwd").arg(&home).args(["-m", "mock/mock"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin").env("HOME", &home).env("TANGO_HOME", &home)
        .env("TANGO_MODE", "auto").env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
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
        let v = rx.recv_timeout(Duration::from_secs(20))
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
        if is(&v) {
            return v;
        }
    };
    wait(&|v| v["type"] == "hello", "hello");
    writeln!(stdin, "{}", json!({
        "id": 1, "cmd": "prompt",
        "text": "read-only",
        "display": "read-only",
        "choiceQuestion": "Which access should be allowed?"
    })).unwrap();
    stdin.flush().unwrap();
    let done = wait(&|v| v["type"] == "result" && v["id"] == 1, "the prompt result");
    assert_eq!(done["ok"], true, "{done}");
    let body = bodies.lock().unwrap()[0].clone();
    let users: Vec<String> = body["messages"].as_array().unwrap().iter()
        .filter(|m| m["role"] == "user").map(|m| m["content"].to_string()).collect();
    assert_eq!(users.len(), 1, "{users:?}");
    assert!(users[0].contains("Which access should be allowed?"), "{users:?}");
    assert!(users[0].contains("read-only"), "{users:?}");
    assert!(!users[0].contains("read-write"), "no option list is leaked: {users:?}");

    writeln!(stdin, "{}", json!({"id": 2, "cmd": "history"})).unwrap();
    stdin.flush().unwrap();
    let h = wait(&|v| v["type"] == "result" && v["id"] == 2, "history");
    let items = h["data"]["items"].as_array().unwrap();
    let user = items.iter().rev().find(|it| it["kind"] == "user").expect("user history item");
    assert_eq!(user["display"], "read-only", "short answer stays the replay display");
    assert!(user["text"].as_str().unwrap_or("").contains("Which access should be allowed?"));
    writeln!(stdin, "{}", json!({"id": 3, "cmd": "shutdown"})).unwrap();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&home);
}
