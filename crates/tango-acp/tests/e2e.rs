//! End to end: the real `tango-acp` binary, the real `tango serve`, a local fake model — and a
//! test that plays the editor.
//!
//! The mapping's golden tests say what the adapter writes; this says it *works*: a prompt runs,
//! a tool asks permission, the answer lets it run, the turn ends, a load replays the transcript,
//! and a cancel lands within the protocol's 1.5 s.
#![cfg(unix)]
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long a cancel may take to come back as `cancelled`.
const CANCEL_BUDGET: Duration = Duration::from_millis(1500);

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// The `tango-serve` binary next to this test's own: `cargo build -p tango-core --bins` puts it
/// there. Named by TANGO_SERVE_BIN when a release build should be exercised instead.
fn serve_bin() -> PathBuf {
    if let Ok(p) = std::env::var("TANGO_SERVE_BIN") {
        return PathBuf::from(p);
    }
    // the test binary lives under target/<profile>/deps (or build/<pkg>/<hash>): walk up to
    // the profile directory, which is where cargo puts every binary of the workspace
    let mut dir = std::env::current_exe().unwrap();
    while let Some(parent) = dir.parent() {
        dir = parent.to_path_buf();
        if dir.file_name().is_some_and(|n| n == "debug" || n == "release") {
            break;
        }
    }
    let bin = dir.join("tango-serve");
    assert!(
        bin.exists(),
        "{} is missing: `cargo build -p tango-core --bins` first (the end-to-end test drives the real serve)",
        bin.display()
    );
    bin
}

/// An OpenAI-compatible endpoint writing one SSE reply per request, from `replies`.
fn fake_model(replies: Vec<Value>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let next = std::sync::Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            let n = next.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 65536];
            let mut req = Vec::new();
            loop {
                let Ok(k) = s.read(&mut buf) else { break };
                if k == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..k]);
                let text = String::from_utf8_lossy(&req).into_owned();
                let whole = text.contains("\r\n\r\n") && {
                    let len = text
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                        .and_then(|l| l.split(':').nth(1).unwrap_or("").trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    req.len() - text.find("\r\n\r\n").unwrap() - 4 >= len
                };
                if whole {
                    break;
                }
            }
            let reply = replies.get(n).cloned().unwrap_or_else(|| json!({"content": "done"}));
            let (delta, finish) = match reply.get("tool").and_then(Value::as_str) {
                Some(command) => {
                    let mut input = json!({"command": command});
                    if reply.get("background") == Some(&json!(true)) {
                        input["background"] = json!(true);
                    }
                    (
                        json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "bash", "arguments": input.to_string()}}]}),
                        "tool_calls",
                    )
                }
                None => (json!({"content": reply["content"].as_str().unwrap_or("done")}), "stop"),
            };
            let chunk = json!({"choices": [{"delta": delta, "finish_reason": finish}]});
            let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    format!("http://{addr}/v1")
}

struct Fixture {
    home: PathBuf,
    ws: PathBuf,
    child: Child,
    rx: mpsc::Receiver<Value>,
    next_id: u64,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // the bash the fake model started may still be sleeping in the workspace
        if let Ok(pid) = std::fs::read_to_string(self.ws.join("bash.pid")) {
            let _ = Command::new("/bin/kill").args(["-9", pid.trim()]).status();
        }
        let _ = std::fs::remove_dir_all(&self.home);
        let _ = std::fs::remove_dir_all(&self.ws);
    }
}

impl Fixture {
    /// One request line; returns the id it was sent with.
    fn send(&mut self, method: &str, params: Value) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string());
        id
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string());
    }

    fn write(&mut self, line: &str) {
        let stdin = self.child.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    /// The next message: a notification or a response, whichever comes first.
    fn next(&mut self, what: &str) -> Value {
        self.try_next(Duration::from_secs(40))
            .unwrap_or_else(|| panic!("timed out waiting for {what}"))
    }

    fn try_next(&mut self, wait: Duration) -> Option<Value> {
        self.rx.recv_timeout(wait).ok()
    }

    /// Read until a message matches, then return it.
    fn until(&mut self, what: &str, mut is: impl FnMut(&Value) -> bool) -> Value {
        loop {
            let v = self.next(what);
            if is(&v) {
                return v;
            }
        }
    }

    fn update(&mut self, kind: &str) -> Value {
        self.until(kind, |v| v["params"]["update"]["sessionUpdate"] == kind)
    }
}

/// Start the adapter against a freshly built serve and a fake model. `mode` is what serve is
/// started in (`ask` makes every tool ask, `auto` never does).
fn start(replies: Vec<Value>, mode: &str) -> Fixture {
    let tag = format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst));
    let base = std::env::temp_dir();
    let home = base.join(format!("tango-acp-home-{tag}"));
    let ws = base.join(format!("tango-acp-ws-{tag}"));
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&ws);
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let base_url = fake_model(replies);
    std::fs::write(
        home.join("models.json"),
        serde_json::to_vec(&json!([{
            "id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
            "baseUrl": base_url, "apiKey": "test-key", "contextWindow": 128000, "maxTokens": 64,
            "retries": 0, "cost": {"input": 0, "output": 0}
        }]))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        home.join("config.json"),
        serde_json::to_vec(&json!({
            "model": "mock/mock", "predictNext": false, "autocompact": "off", "retries": 0,
            "hooks": {}, "mcpServers": {}, "warming": false, "lspDiagnostics": false,
            "snapshotAsk": false, "language": "en", "checkpoint": false
        }))
        .unwrap(),
    )
    .unwrap();
    let path = std::env::join_paths([
        home.join("bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
        PathBuf::from("/usr/local/bin"),
    ])
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tango-acp"))
        .env_clear()
        .env("PATH", path)
        .env("HOME", &home)
        .env("TANGO_HOME", &home)
        .env("TANGO_BIN", serve_bin())
        .env("TANGO_MODE", mode)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(std::fs::File::create(home.join("acp.err")).unwrap()))
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    Fixture { home, ws, child, rx, next_id: 0 }
}

fn handshake(f: &mut Fixture) -> String {
    let id = f.send("initialize", json!({"protocolVersion": 1, "clientCapabilities": {}}));
    let v = f.until("the initialize answer", |v| v["id"] == json!(id));
    assert_eq!(v["result"]["protocolVersion"], 1);
    assert_eq!(v["result"]["agentCapabilities"]["loadSession"], true);

    let id = f.send("session/new", json!({"cwd": f.ws.to_string_lossy(), "mcpServers": []}));
    // the commands the adapter offers come first, the answer last
    let mut commands = false;
    let v = f.until("the new-session answer", |v| {
        commands |= v["params"]["update"]["sessionUpdate"] == "available_commands_update";
        v["id"] == json!(id)
    });
    assert!(commands, "a client is told what it can run before it prompts");
    v["result"]["sessionId"].as_str().expect("a session id").to_string()
}

#[test]
fn a_prompt_runs_a_tool_behind_a_permission_ask_and_ends_the_turn() {
    let mut f = start(
        vec![
            json!({"tool": "echo made > made.txt"}),
            json!({"content": "I made the file."}),
        ],
        // every command asks: the permission round trip is what this test is about
        "confirm",
    );
    let ws = f.ws.clone();
    let session = handshake(&mut f);

    let id = f.send(
        "session/prompt",
        json!({"sessionId": session, "prompt": [{"type": "text", "text": "make a file"}]}),
    );
    let call = f.update("tool_call");
    let call_id = call["params"]["update"]["toolCallId"].as_str().unwrap().to_string();
    assert_eq!(call["params"]["update"]["kind"], "execute");

    let ask = f.until("the permission ask", |v| v["method"] == json!("session/request_permission"));
    assert_eq!(ask["params"]["toolCall"]["toolCallId"], json!(call_id));
    let ask_id = ask["id"].clone();
    f.write(&json!({"jsonrpc": "2.0", "id": ask_id, "result": {"outcome": {"outcome": "selected", "optionId": "allow"}}}).to_string());

    let done = f.update("tool_call_update");
    assert_eq!(done["params"]["update"]["fields"]["status"], "completed", "{done}");

    let text = f.until("the answer's text", |v| {
        v["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
    });
    assert!(text["params"]["update"]["content"]["text"].as_str().unwrap().contains("made the file"));

    let end = f.until("the prompt answer", |v| v["id"] == json!(id));
    assert_eq!(end["result"]["stopReason"], "end_turn");
    assert_eq!(std::fs::read_to_string(ws.join("made.txt")).unwrap().trim(), "made");

    // the same session opens again elsewhere: the transcript is replayed before the answer
    let load = f.send("session/load", json!({"sessionId": session, "cwd": ws.to_string_lossy(), "mcpServers": []}));
    let user = f.until("the user message", |v| v["params"]["update"]["sessionUpdate"] == "user_message_chunk");
    assert_eq!(user["params"]["update"]["content"]["text"], "make a file");
    f.until("the replayed answer", |v| {
        v["params"]["update"]["content"]["text"].as_str().is_some_and(|t| t.contains("made the file"))
            && v["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
    });
    let loaded = f.until("the load answer", |v| v["id"] == json!(load));
    assert!(loaded["result"]["modes"]["availableModes"].is_array(), "{loaded}");
}

/// A `continue` background process ends after the user's only prompt: ACP triggers the
/// reconciliation itself at the idle boundary, and the follow-up reaches the editor without
/// another session/prompt.
#[test]
fn a_background_completion_continues_without_a_second_user_prompt() {
    let mut f = start(
        vec![
            json!({"tool": "sleep 3", "background": true}),
            json!({"content": "started it"}),
            json!({"content": "background follow-up: build is green"}),
        ],
        "auto",
    );
    let _session = handshake(&mut f);
    let prompt = f.send(
        "session/prompt",
        json!({"prompt": [{"type": "text", "text": "start the long build"}]}),
    );
    let turn = f.until("the first prompt's answer", |v| v["id"] == json!(prompt));
    assert_eq!(turn["result"]["stopReason"], "end_turn", "{turn}");

    // no second session/prompt is sent: the adapter's own idle heartbeat asks serve once
    let follow = f.until("the automatic background follow-up", |v| {
        v["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
            && v["params"]["update"]["content"]["text"]
                .as_str()
                .is_some_and(|t| t.contains("background follow-up"))
    });
    assert!(
        follow["params"]["sessionId"].as_str().is_some(),
        "the update belongs to the session: {follow}"
    );
    let done = f.until("the background handling notice", |v| {
        v.to_string().contains("Background results handled")
    });
    assert!(done.is_object(), "{done}");
}

#[test]
fn a_cancel_ends_the_running_turn_as_cancelled_inside_the_budget() {
    let mut f = start(vec![json!({"tool": "echo $$ > bash.pid; sleep 30"})], "auto");
    let session = handshake(&mut f);
    let id = f.send(
        "session/prompt",
        json!({"sessionId": session, "prompt": [{"type": "text", "text": "sleep a while"}]}),
    );
    // the tool is running (auto mode: no ask) before the cancel goes out
    f.until("the running tool", |v| {
        v["params"]["update"]["sessionUpdate"] == "tool_call"
            && v["params"]["update"]["status"] == "in_progress"
    });
    std::thread::sleep(Duration::from_millis(200));
    let t0 = Instant::now();
    f.notify("session/cancel", json!({"sessionId": session}));
    let end = f.until("the cancelled answer", |v| v["id"] == json!(id));
    let took = t0.elapsed();
    assert_eq!(end["result"]["stopReason"], "cancelled", "{end}");
    assert!(took < CANCEL_BUDGET, "a cancel took {took:?}, the protocol allows {CANCEL_BUDGET:?}");
}

#[test]
fn a_second_prompt_comes_after_the_first_and_the_connection_closes_cleanly() {
    let mut f = start(vec![json!({"content": "one"}), json!({"content": "two"})], "auto");
    let session = handshake(&mut f);
    for (n, want) in [(0, "one"), (1, "two")] {
        let id = f.send(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": format!("turn {n}")}]}),
        );
        let v = f.until("the answer", |v| v["id"] == json!(id));
        assert_eq!(v["result"]["stopReason"], "end_turn");
        let _ = want;
    }
    // closing stdin is how an editor quits: the adapter shuts the child down and exits 0
    drop(f.child.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(Some(status)) = f.child.try_wait() {
            assert!(status.success(), "{status}");
            return;
        }
        assert!(Instant::now() < deadline, "the adapter did not exit on stdin EOF");
        std::thread::sleep(Duration::from_millis(50));
    }
}
