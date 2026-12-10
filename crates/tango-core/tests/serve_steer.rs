//! End to end: Steer. A steered message stops the running model call at once. The turn stays,
//! and the new sentence is the next user message. The work already done stays in the context.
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
                let slow = last_user.contains("slow");
                // headers at once, then the answer: a slow one streams a piece every 200ms for 4s
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n");
                // "slow edit": the first answer writes a file (a tool call), the follow-up is slow
                let first_of_edit = last_user.contains("slow edit") && !has_result;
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
fn steer_stops_the_model_call_and_continues_with_the_new_sentence() {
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
    wait(&|v| v["type"] == "stream" && v["event"]["delta"] == "old answer ", "the model has started answering");
    let t = Instant::now();
    writeln!(stdin, "{}", json!({"id": 2, "cmd": "steer", "text": "in English please"})).unwrap();
    let r = wait(&|v| v["type"] == "result" && v["id"] == 2, "the steer reply");
    assert_eq!(r["data"]["steered"], true, "{r}");
    let steered = wait(&|v| v["type"] == "steered", "the steered frame");
    assert!(t.elapsed() < Duration::from_secs(2), "the running turn stopped at once: {:?}", t.elapsed());
    assert_eq!(steered["text"], "in English please", "the frame is the new sentence alone");
    let done = wait(&|v| v["type"] == "result" && v["id"] == 1, "the prompt's own result");
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(done["data"]["stopReason"], "stop", "it finished, not aborted: {done}");
    // the continuation is a second user message. The original stays, and so does the
    // partial answer the stopped call had already streamed.
    let last = bodies.lock().unwrap().last().cloned().unwrap();
    let users: Vec<String> = last["messages"].as_array().unwrap().iter()
        .filter(|m| m["role"] == "user").map(|m| m["content"].to_string()).collect();
    assert_eq!(users.len(), 2, "original, then the steer: {users:?}");
    assert!(users[0].contains("write the report") && !users[0].contains("in English please"), "{users:?}");
    assert!(users[1].contains("in English please") && !users[1].contains("write the report"), "{users:?}");
    assert!(last.to_string().contains("old answer"), "the partial answer stays in the context: {last}");
    // no turn running: a steer is refused, and the client sends the words as a prompt instead
    writeln!(stdin, "{}", json!({"id": 3, "cmd": "steer", "text": "late"})).unwrap();
    let r = wait(&|v| v["type"] == "result" && v["id"] == 3, "the late steer");
    assert_eq!(r["data"]["steered"], false, "{r}");
    writeln!(stdin, "{}", json!({"id": 4, "cmd": "shutdown"})).unwrap();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_steer_keeps_the_attempt_and_continues_with_the_new_sentence() {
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
    assert_eq!(steered["text"], "also add a summary");
    let done = wait(&|v| v["type"] == "result" && v["id"] == 1, "the prompt's result");
    assert_eq!(done["ok"], true, "{done}");
    // the file stays as the stopped attempt left it: no automatic undo
    assert_eq!(std::fs::read_to_string(home.join("draft.md")).unwrap(), "first draft\n");
    // the next request still has the write, and the steer is its own user message
    let last = bodies.lock().unwrap().last().cloned().unwrap();
    let msgs = last["messages"].as_array().unwrap();
    let users: Vec<String> = msgs.iter()
        .filter(|m| m["role"] == "user").map(|m| m["content"].to_string()).collect();
    assert!(users.iter().any(|u| u.contains("draft the notes") && !u.contains("also add a summary")), "{users:?}");
    assert_eq!(users.last().map(|u| u.contains("also add a summary") && !u.contains("draft the notes")), Some(true), "{users:?}");
    assert!(last.to_string().contains("draft.md"), "the write stays in the context: {last}");
    assert!(!last.to_string().contains("[Steer note]"), "no note is spliced in: {last}");
    writeln!(stdin, "{}", json!({"id": 9, "cmd": "history"})).unwrap();
    let h = wait(&|v| v["type"] == "result" && v["id"] == 9, "history");
    let users: Vec<Value> = h["data"]["items"].as_array().unwrap().iter().filter(|i| i["kind"] == "user").cloned().collect();
    assert!(users.iter().any(|u| u["text"] == "slow edit: draft the notes"), "{users:?}");
    assert_eq!(users.last().unwrap()["text"], "also add a summary", "{users:?}");
    assert!(users.last().unwrap().get("display").is_none(), "the steer has no combined display");
    writeln!(stdin, "{}", json!({"id": 3, "cmd": "shutdown"})).unwrap();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&home);
}

/// Ctrl+C bumps the turn's generation, then a steer can still arrive while the prompt is
/// unwinding. That steer was accepted (`steered: true`) and then thrown away, so the words
/// never reached the model. It must continue the turn with those words.
#[test]
fn a_steer_after_an_interrupt_still_continues_with_the_new_sentence() {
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
    assert_eq!(steered["text"], "in English please");
    let done = wait(&|v| v["type"] == "result" && v["id"] == 1, "the prompt's own result");
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(done["data"]["stopReason"], "stop", "the steer ran, it did not die as aborted: {done}");
    let last = bodies.lock().unwrap().last().cloned().unwrap();
    let users: Vec<String> = last["messages"].as_array().unwrap().iter()
        .filter(|m| m["role"] == "user").map(|m| m["content"].to_string()).collect();
    assert!(users.iter().any(|u| u.contains("write the report") && !u.contains("in English please")), "{users:?}");
    assert!(users.iter().any(|u| u.contains("in English please") && !u.contains("write the report")), "{users:?}");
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

/// Ctrl+C during `/flow review` must stop the reviewer's model call, not wait it out, and
/// must not start the fix pass. A prompt with flow on does not start that review itself.
#[test]
fn ctrl_c_during_a_flow_review_stops_the_review() {
    let home = std::env::temp_dir().join(format!("tango-review-interrupt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let git = |args: &[&str]| {
        let st = Command::new("git").arg("-C").arg(&home).args(args).status().unwrap();
        assert!(st.success(), "git {args:?}");
    };
    git(&["init"]);
    git(&["config", "user.email", "t@tango.test"]);
    git(&["config", "user.name", "tango"]);
    std::fs::write(home.join("notes.txt"), "hello\n").unwrap();
    git(&["add", "notes.txt"]);
    git(&["commit", "-m", "init"]);
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = bodies.clone();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let Ok(mut s) = s else { break };
            let seen = seen.clone();
            std::thread::spawn(move || {
                let mut req = Vec::new();
                let mut buf = [0u8; 65536];
                let body = loop {
                    let Ok(k) = s.read(&mut buf) else { return };
                    if k == 0 { return; }
                    req.extend_from_slice(&buf[..k]);
                    let t = String::from_utf8_lossy(&req).into_owned();
                    let Some(head) = t.find("\r\n\r\n") else { continue };
                    let len = t[..head].lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                    if req.len() - head - 4 >= len {
                        break serde_json::from_slice::<Value>(&req[head + 4..]).unwrap_or(Value::Null);
                    }
                };
                let last_user = body["messages"].as_array().and_then(|m| m.iter().rev().find(|m| m["role"] == "user")).map(|m| m["content"].to_string()).unwrap_or_default();
                let tools_n = body["tools"].as_array().map(|a| a.len()).unwrap_or(0);
                let has_result = body.to_string().contains("tool_call_id");
                seen.lock().unwrap().push(body);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n");
                if last_user.contains("Review this diff") {
                    for _ in 0..40 {
                        let piece = json!({"choices": [{"delta": {"content": "still reviewing "}}]});
                        if write!(s, "data: {piece}\n\n").is_err() { return; }
                        let _ = s.flush();
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    return;
                }
                if tools_n == 0 {
                    let end = json!({"choices": [{"delta": {"content": "plan: no"}, "finish_reason": "stop"}]});
                    let _ = write!(s, "data: {end}\n\ndata: [DONE]\n\n");
                    return;
                }
                if !has_result {
                    let args = json!({"path": "notes.txt", "content": "edited\n"}).to_string();
                    let call = json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "w1", "function": {"name": "write", "arguments": args}}]}, "finish_reason": "tool_calls"}]});
                    let _ = write!(s, "data: {call}\n\ndata: [DONE]\n\n");
                    return;
                }
                let end = json!({"choices": [{"delta": {"content": "implemented"}, "finish_reason": "stop"}]});
                let _ = write!(s, "data: {end}\n\ndata: [DONE]\n\n");
            });
        }
    });
    let model = json!([{"id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
        "baseUrl": format!("http://{addr}/v1"), "apiKey": "k", "contextWindow": 128000, "retries": 0}]);
    std::fs::write(home.join("models.json"), model.to_string()).unwrap();
    let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false, "snapshotAsk": false,
        "language": "en", "mcpServers": {}, "hooks": {},
        "subAgents": [{"name": "reviewer", "description": "reviews a diff", "readonly": true}]});
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tango-serve"));
    cmd.arg("--cwd").arg(&home).args(["-m", "mock/mock"])
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()))
        .env("HOME", &home).env("TANGO_HOME", &home)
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
        if is(&v) { return v; }
    };
    wait(&|v| v["type"] == "hello", "hello");
    writeln!(stdin, "{}", json!({"id": 7, "cmd": "flow", "on": "on"})).unwrap();
    let flow = wait(&|v| v["type"] == "result" && v["id"] == 7, "flow on");
    assert_eq!(flow["data"]["on"], true, "{flow}");
    writeln!(stdin, "{}", json!({"id": 1, "cmd": "prompt", "text": "edit the notes"})).unwrap();
    let wrote = wait(&|v| v["type"] == "result" && v["id"] == 1, "the prompt ends without a review");
    assert_eq!(wrote["ok"], true, "{wrote}");
    assert!(
        !bodies.lock().unwrap().iter().any(|b| b.to_string().contains("Review this diff")),
        "flow on does not start the reviewer"
    );
    writeln!(stdin, "{}", json!({"id": 9, "cmd": "flow_review"})).unwrap();
    wait(&|v| v["type"] == "notice" && v["text"] == "Reviewing", "the review notice");
    let review_sent = Instant::now();
    while review_sent.elapsed() < Duration::from_secs(10)
        && !bodies.lock().unwrap().iter().any(|b| b.to_string().contains("Review this diff"))
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        bodies.lock().unwrap().iter().any(|b| b.to_string().contains("Review this diff")),
        "the reviewer never called the model"
    );
    let started = Instant::now();
    writeln!(stdin, "{}", json!({"id": 8, "cmd": "interrupt"})).unwrap();
    let done = wait(&|v| v["type"] == "result" && v["id"] == 9, "the review ends");
    assert!(started.elapsed() < Duration::from_secs(8), "the review kept running for {:?}\n{done}", started.elapsed());
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(done["data"]["flowReview"], "stopped", "{done}");
    let sent = bodies.lock().unwrap().clone();
    let reviews = sent.iter().filter(|b| b.to_string().contains("Review this diff")).count();
    assert_eq!(reviews, 1, "the review starts once and is not followed by a fix pass: {reviews}\n{done}");
    writeln!(stdin, "{}", json!({"id": 3, "cmd": "shutdown"})).unwrap();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&home);
}
