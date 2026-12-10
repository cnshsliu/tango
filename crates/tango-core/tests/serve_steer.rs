//! End to end: Steer. A steered message stops the running prompt at once; the prompt runs again
//! with the message after it, as one prompt, and the stopped attempt leaves the conversation.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// An OpenAI-compatible endpoint. A request whose last user message says "slow" waits 4s (the
/// turn to steer); every request body is kept so the test can read what the model was sent.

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
                let has_result = body.to_string().contains("tool_call_id");
                bodies.lock().unwrap().push(body);
                let steered = last_user.contains("supplement");
                let slow = last_user.contains("slow") && !steered;
                // headers at once, then the answer: a slow one streams a piece every 200ms for 4s
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n");
                // "slow edit": the first answer writes a file (a tool call), the follow-up is slow
                let first_of_edit = last_user.contains("slow edit") && !steered && !has_result;
                if first_of_edit {
                    let args = json!({"path": "draft.md", "content": "first draft\n"}).to_string();
                    let call = json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "w1", "function": {"name": "write", "arguments": args}}]}, "finish_reason": "tool_calls"}]});
                    let _ = write!(s, "data: {call}\n\ndata: [DONE]\n\n");
                    return;
                }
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
    assert_eq!(steered["text"], "slow: write the report\n\n(supplement) in English please", "the marker follows the interface language (en)");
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

#[test]
fn a_steered_rerun_is_told_which_files_the_stopped_attempt_changed() {
    let home = std::env::temp_dir().join(format!("tango-steer-e2e-files-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let model = json!([{"id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
        "baseUrl": fake_model(bodies.clone()), "apiKey": "k", "contextWindow": 128000, "retries": 0}]);
    std::fs::write(home.join("models.json"), model.to_string()).unwrap();
    let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false, "snapshotAsk": false,
        "checkpoint": "off", "language": "en", "mcpServers": {}, "hooks": {}});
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
        let v = rx.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| panic!("timed out waiting for {what}"));
        if is(&v) {
            return v;
        }
    };
    wait(&|v| v["type"] == "hello", "hello");
    writeln!(stdin, "{}", json!({"id": 1, "cmd": "prompt", "text": "slow edit: draft the notes"})).unwrap();
    // the write ran (its result is in) and the slow follow-up is streaming
    wait(&|v| v["type"] == "tool_result", "the write's result");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(std::fs::read_to_string(home.join("draft.md")).unwrap(), "first draft\n");
    writeln!(stdin, "{}", json!({"id": 2, "cmd": "steer", "text": "also add a summary"})).unwrap();
    let steered = wait(&|v| v["type"] == "steered", "the steered frame");
    assert_eq!(steered["text"], "slow edit: draft the notes\n\n(supplement) also add a summary", "the bubble has no note");
    let done = wait(&|v| v["type"] == "result" && v["id"] == 1, "the prompt's result");
    assert_eq!(done["ok"], true, "{done}");
    // the file stays as the stopped attempt left it: no automatic undo
    assert_eq!(std::fs::read_to_string(home.join("draft.md")).unwrap(), "first draft\n");
    // the rerun's one user message carries the prompt, the steer, and the note naming the file
    let last = bodies.lock().unwrap().last().cloned().unwrap();
    let users: Vec<String> = last["messages"].as_array().unwrap().iter()
        .filter(|m| m["role"] == "user").map(|m| m["content"].to_string()).collect();
    assert_eq!(users.len(), 1, "{users:?}");
    assert!(users[0].contains("also add a summary"), "{users:?}");
    assert!(users[0].contains("[Steer note]") && users[0].contains("draft.md") && users[0].contains("not undone"), "{users:?}");
    // the chat history after /resume shows the combined prompt, not the note
    writeln!(stdin, "{}", json!({"id": 9, "cmd": "history"})).unwrap();
    let h = wait(&|v| v["type"] == "result" && v["id"] == 9, "history");
    let user = h["data"]["items"].as_array().unwrap().iter().rev().find(|i| i["kind"] == "user").unwrap().clone();
    assert_eq!(user["display"], "slow edit: draft the notes\n\n(supplement) also add a summary", "{user}");
    writeln!(stdin, "{}", json!({"id": 3, "cmd": "shutdown"})).unwrap();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&home);
}

/// Ctrl+C bumps the turn's generation, then a steer can still arrive while the prompt is
/// unwinding. That steer was accepted (`steered: true`) and then thrown away, so the words
/// never reached the model. It must rerun the prompt.
#[test]
fn a_steer_after_an_interrupt_still_reruns_the_prompt() {
    let home = std::env::temp_dir().join(format!("tango-steer-after-interrupt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let model = json!([{"id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
        "baseUrl": fake_model(bodies.clone()), "apiKey": "k", "contextWindow": 128000, "retries": 0}]);
    std::fs::write(home.join("models.json"), model.to_string()).unwrap();
    let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false, "snapshotAsk": false,
        "language": "en", "mcpServers": {}, "hooks": {}});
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
        let v = rx.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| panic!("timed out waiting for {what}"));
        if is(&v) {
            return v;
        }
    };
    wait(&|v| v["type"] == "hello", "hello");
    writeln!(stdin, "{}", json!({"id": 1, "cmd": "prompt", "text": "slow: write the report"})).unwrap();
    wait(&|v| v["type"] == "stream", "the model has started");
    writeln!(stdin, "{}", json!({"id": 8, "cmd": "interrupt"})).unwrap();
    writeln!(stdin, "{}", json!({"id": 2, "cmd": "steer", "text": "in English please"})).unwrap();
    let r = wait(&|v| v["type"] == "result" && v["id"] == 2, "the steer reply");
    assert_eq!(r["data"]["steered"], true, "{r}");
    let steered = wait(&|v| v["type"] == "steered", "the steered frame");
    assert_eq!(steered["text"], "slow: write the report\n\n(supplement) in English please");
    let done = wait(&|v| v["type"] == "result" && v["id"] == 1, "the prompt's own result");
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(done["data"]["stopReason"], "stop", "the steer ran, it did not die as aborted: {done}");
    let last = bodies.lock().unwrap().last().cloned().unwrap();
    let users: Vec<String> = last["messages"].as_array().unwrap().iter()
        .filter(|m| m["role"] == "user").map(|m| m["content"].to_string()).collect();
    assert!(users.iter().any(|u| u.contains("in English please")), "{users:?}");
    writeln!(stdin, "{}", json!({"id": 3, "cmd": "shutdown"})).unwrap();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&home);
}

/// A steer already waiting is cancelled when an interrupt lands before the prompt restarts.
#[test]
fn an_interrupt_after_a_steer_cancels_that_steer() {
    let home = std::env::temp_dir().join(format!("tango-steer-then-interrupt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let model = json!([{"id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
        "baseUrl": fake_model(bodies.clone()), "apiKey": "k", "contextWindow": 128000, "retries": 0}]);
    std::fs::write(home.join("models.json"), model.to_string()).unwrap();
    let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false, "snapshotAsk": false,
        "language": "en", "mcpServers": {}, "hooks": {}});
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
    let until = |is: &dyn Fn(&Value) -> bool, what: &str| {
        let mut seen = Vec::new();
        loop {
            let v = rx.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| panic!("timed out waiting for {what}"));
            let hit = is(&v);
            seen.push(v);
            if hit {
                return seen;
            }
        }
    };
    let hello = until(&|v| v["type"] == "hello", "hello");
    assert!(hello.iter().any(|v| v["type"] == "hello"));
    writeln!(stdin, "{}", json!({"id": 1, "cmd": "prompt", "text": "slow: write the report"})).unwrap();
    let _ = until(&|v| v["type"] == "stream", "the model has started");
    writeln!(stdin, "{}", json!({"id": 2, "cmd": "steer", "text": "in English please"})).unwrap();
    writeln!(stdin, "{}", json!({"id": 8, "cmd": "interrupt"})).unwrap();
    let seen = until(&|v| v["type"] == "result" && v["id"] == 1, "the prompt's own result");
    let steer = seen.iter().find(|v| v["type"] == "result" && v["id"] == 2).expect("the steer reply");
    assert_eq!(steer["data"]["steered"], true, "{steer}");
    assert!(seen.iter().all(|v| v["type"] != "steered"), "the interrupt cancelled the steer: {seen:?}");
    let done = seen.last().unwrap();
    assert_eq!(done["data"]["stopReason"], "aborted", "{done}");
    let sent = bodies.lock().unwrap().clone();
    assert!(sent.iter().all(|b| !b.to_string().contains("in English please")), "the cancelled steer never reached the model: {sent:?}");
    writeln!(stdin, "{}", json!({"id": 3, "cmd": "shutdown"})).unwrap();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&home);
}
