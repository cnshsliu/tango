//! End to end: the real backend, the real `tango serve`, a local fake model, no window.
//!
//! The plan's rule for this face — "backend commands must be testable without a window" — is
//! what these tests are: [`Backend`] takes an [`Emit`] sink, so the window is replaced by a list
//! and everything else (spawn, frames, permission round trip, an interrupt) is the real thing.
#![cfg(unix)]
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tango_desktop::{Backend, Emit, StartArgs};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn serve_bin() -> PathBuf {
    if let Ok(p) = std::env::var("TANGO_SERVE_BIN") {
        return PathBuf::from(p);
    }
    // this crate is its own workspace, so the serve binary lives in the repository's target/:
    // next to this test's profile directory, or in the repo's (debug, then release)
    let mut candidates = Vec::new();
    let mut dir = std::env::current_exe().unwrap();
    while let Some(parent) = dir.parent() {
        dir = parent.to_path_buf();
        if dir.file_name().is_some_and(|n| n == "debug" || n == "release") {
            candidates.push(dir.join("tango-serve"));
            break;
        }
    }
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    for profile in ["debug", "release"] {
        candidates.push(repo.join("target").join(profile).join("tango-serve"));
    }
    for c in &candidates {
        if c.exists() {
            return c.clone();
        }
    }
    panic!(
        "no tango-serve near {:?}: `cargo build -p tango-core --bins` in the repository first",
        candidates
    );
}

/// The tests set process-wide environment (HOME, TANGO_BIN, …): one at a time.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// An OpenAI-compatible endpoint: one SSE reply per request, from `replies`.
fn fake_model(replies: Vec<Value>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let next = Arc::new(AtomicUsize::new(0));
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

/// The sink the window would be: every event lands in a channel.
struct Listener(Arc<std::sync::Mutex<Vec<(String, Value)>>>);

impl Emit for Listener {
    fn emit(&self, event: &str, payload: Value) {
        self.0.lock().unwrap().push((event.to_string(), payload));
    }
}

struct Fixture {
    home: PathBuf,
    ws: PathBuf,
    backend: Backend,
    events: Arc<std::sync::Mutex<Vec<(String, Value)>>>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.backend.shutdown();
        if let Ok(pid) = std::fs::read_to_string(self.ws.join("bash.pid")) {
            let _ = Command::new("/bin/kill")
                .args(["-9", pid.trim()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        let _ = std::fs::remove_dir_all(&self.home);
        let _ = std::fs::remove_dir_all(&self.ws);
    }
}

impl Fixture {
    fn rx(&self) -> Receiver<(String, Value)> {
        // the backend's sink is a list; turn "wait for one more" into a channel read
        let (tx, rx) = channel();
        let seen = self.events.clone();
        let mut have = seen.lock().unwrap().len();
        std::thread::spawn(move || {
            loop {
                let now = seen.lock().unwrap().clone();
                while have < now.len() {
                    let _ = tx.send(now[have].clone());
                    have += 1;
                }
                if tx.send(("".into(), Value::Null)).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        rx
    }

    /// The next event whose payload matches.
    fn until(&self, what: &str, mut is: impl FnMut(&str, &Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(40);
        let mut seen = 0;
        loop {
            let all = self.events.lock().unwrap().clone();
            while seen < all.len() {
                let (event, payload) = &all[seen];
                seen += 1;
                if is(event, payload) {
                    return payload.clone();
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn frames_from(&self, epoch: u64) -> Vec<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|(e, v)| e == "frame" && v["_epoch"] == json!(epoch))
            .map(|(_, v)| v.clone())
            .collect()
    }
}

fn start(replies: Vec<Value>, mode: &str) -> Fixture {
    let tag = format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst));
    let base = std::env::temp_dir();
    let home = base.join(format!("tango-desktop-home-{tag}"));
    let ws = base.join(format!("tango-desktop-ws-{tag}"));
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
    // The window tells serve what to open; the shell it was launched from may carry the
    // exports of a tango pane (`TANGO_RESUME`, `TANGO_MODEL` — this suite is often run from
    // one), and serve reads those as its own. Scrub them so the fixture is the whole input.
    for key in ["TANGO_RESUME", "TANGO_MODEL"] {
        std::env::remove_var(key);
    }
    std::env::set_var("TANGO_HOME", &home);
    std::env::set_var("HOME", &home);
    std::env::set_var("TANGO_BIN", serve_bin());
    std::env::set_var("TANGO_MODE", mode);
    std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
    std::env::set_var("no_proxy", "127.0.0.1,localhost");
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let backend = Backend::new(Arc::new(Listener(events.clone())));
    Fixture { home, ws, backend, events }
}

#[test]
fn a_window_opens_the_session_it_is_told_to() {
    let _serial = serial();
    let f = start(vec![], "confirm");
    f.backend.start(StartArgs { cwd: Some(f.ws.to_string_lossy().into_owned()), resume: None }).unwrap();
    let hello = f.until("hello", |e, v| e == "frame" && v["type"] == "hello");
    assert!(!hello["sessionId"].as_str().unwrap().is_empty());
    assert_eq!(hello["mode"], "confirm", "a new session asks, like the TUI's own");
    assert!(hello["tools"].as_array().is_some_and(|a| !a.is_empty()));
    assert_eq!(hello["_epoch"], f.backend.epoch());
}

#[test]
fn a_prompt_streams_text_a_tool_and_its_answer() {
    let _serial = serial();
    let f = start(vec![json!({"tool": "echo made > made.txt"}), json!({"content": "I made it."})], "confirm");
    let ws = f.ws.clone();
    f.backend.start(StartArgs { cwd: Some(ws.to_string_lossy().into_owned()), resume: None }).unwrap();
    let hello = f.until("hello", |e, v| e == "frame" && v["type"] == "hello");
    let session = hello["sessionId"].as_str().unwrap().to_string();
    f.backend
        .send(&json!({"id": 10, "cmd": "prompt", "text": "make a file"}).to_string())
        .unwrap();

    let call = f.until("the tool's start", |e, v| e == "frame" && v["type"] == "stream"
        && v["event"]["type"] == "tool_call_start");
    assert_eq!(call["event"]["name"], "bash");

    let ask = f.until("the permission ask", |e, v| e == "frame" && v["type"] == "permission_request");
    f.backend
        .send(&json!({"id": 11, "cmd": "permission", "request": ask["request"], "allow": true}).to_string())
        .unwrap();

    let text = f.until("the answer's text", |e, v| e == "frame" && v["type"] == "stream"
        && v["event"]["type"] == "text");
    assert_eq!(text["event"]["delta"], "I made it.");
    let end = f.until("the prompt's result", |e, v| e == "frame" && v["type"] == "result" && v["id"] == 10);
    assert_eq!(end["ok"], true);
    assert_eq!(end["data"]["stopReason"], "stop");
    assert_eq!(std::fs::read_to_string(ws.join("made.txt")).unwrap().trim(), "made");
    assert!(!session.is_empty());

    // the window's own history command answers, which is how a reopened window redraws
    f.backend.send(&json!({"id": 12, "cmd": "history"}).to_string()).unwrap();
    let history = f.until("the history", |e, v| e == "frame" && v["type"] == "result" && v["id"] == 12);
    let items = history["data"]["items"].as_array().unwrap();
    assert!(items.iter().any(|i| i["kind"] == "tool" && i["name"] == "bash"), "{items:?}");
}

#[test]
fn an_interrupt_stops_the_turn_inside_the_tui_budget() {
    let _serial = serial();
    let f = start(vec![json!({"tool": "echo $$ > bash.pid; sleep 30"})], "auto");
    f.backend.start(StartArgs { cwd: Some(f.ws.to_string_lossy().into_owned()), resume: None }).unwrap();
    f.until("hello", |e, v| e == "frame" && v["type"] == "hello");
    f.backend.send(&json!({"id": 10, "cmd": "prompt", "text": "sleep a while"}).to_string()).unwrap();
    f.until("the tool running", |e, v| e == "frame" && v["type"] == "stream"
        && v["event"]["type"] == "tool_call_start");
    std::thread::sleep(Duration::from_millis(200));
    let t0 = Instant::now();
    f.backend.send(&json!({"cmd": "interrupt"}).to_string()).unwrap();
    let end = f.until("the interrupted turn", |e, v| e == "frame" && v["type"] == "result" && v["id"] == 10);
    let took = t0.elapsed();
    assert_eq!(end["data"]["stopReason"], "aborted");
    assert!(took < Duration::from_millis(1500), "an interrupt took {took:?}");
}

#[test]
fn switching_sessions_replaces_the_child_and_old_frames_are_epoch_tagged() {
    let _serial = serial();
    let f = start(vec![], "auto");
    f.backend.start(StartArgs { cwd: Some(f.ws.to_string_lossy().into_owned()), resume: None }).unwrap();
    let first = f.until("hello", |e, v| e == "frame" && v["type"] == "hello");
    let epoch1 = first["_epoch"].as_u64().unwrap();
    f.backend.start(StartArgs { cwd: Some(f.ws.to_string_lossy().into_owned()), resume: None }).unwrap();
    let second = f.until("the second hello", |e, v| e == "frame" && v["type"] == "hello" && v["_epoch"] != json!(epoch1));
    assert!(second["_epoch"].as_u64().unwrap() > epoch1);
    // every frame this backend emitted belongs to one of the two epochs
    let epochs: std::collections::HashSet<u64> = f.frames_from(epoch1).iter().filter_map(|v| v["_epoch"].as_u64()).collect();
    assert_eq!(epochs.len(), 1, "a replaced child's frames are told apart");
}

#[test]
fn a_background_finish_and_outcome_handshake_pass_through_the_desktop_backend() {
    let _serial = serial();
    let f = start(
        vec![
            json!({"tool": "sleep 3", "background": true}),
            json!({"content": "started"}),
            json!({"content": "background handled"}),
        ],
        "auto",
    );
    f.backend
        .start(StartArgs { cwd: Some(f.ws.to_string_lossy().into_owned()), resume: None })
        .unwrap();
    f.until("hello", |e, v| e == "frame" && v["type"] == "hello");
    f.backend
        .send(&json!({"id": 10, "cmd": "prompt", "text": "start the long build"}).to_string())
        .unwrap();
    let end = f.until("the first turn's result", |e, v| {
        e == "frame" && v["type"] == "result" && v["id"] == 10
    });
    assert_eq!(end["ok"], true, "{end}");
    assert_eq!(end["data"]["stopReason"], "stop", "{end}");

    let bg = f.until("the live background finished frame", |e, v| {
        e == "frame" && v["type"] == "background" && v["event"] == "finished"
    });
    assert_eq!(bg["pendingReconcile"], true, "{bg}");
    let uid = bg["item"]["uid"].as_str().expect("uid").to_string();

    // the window's BackgroundReconciler sends this exact handshake when its safe predicate holds
    f.backend
        .send(
            &json!({"id": 11, "cmd": "background_reconcile", "uids": [uid], "waitForOutcome": true})
                .to_string(),
        )
        .unwrap();
    let done = f.until("the reconciliation outcome", |e, v| {
        e == "frame" && v["type"] == "result" && v["id"] == 11
    });
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(done["data"]["completed"], true, "{done}");
    let follow = f.until("the automatic follow-up text", |e, v| {
        e == "frame"
            && v["type"] == "stream"
            && v["event"]["type"] == "text"
            && v["event"]["delta"]
                .as_str()
                .is_some_and(|d| d.contains("background handled"))
    });
    assert!(!follow.is_null());
}

#[test]
fn a_command_that_is_not_json_is_refused_and_so_is_one_without_a_session() {
    let _serial = serial();
    let f = start(vec![], "auto");
    assert!(f.backend.send("not json").is_err());
    assert!(f.backend.send(r#"{"id":1}"#).is_err(), "a command needs a cmd");
    assert!(f.backend.send(r#"{"id":1,"cmd":"status"}"#).is_err(), "nothing is open yet");
    f.backend.start(StartArgs { cwd: Some(f.ws.to_string_lossy().into_owned()), resume: None }).unwrap();
    f.until("hello", |e, v| e == "frame" && v["type"] == "hello");
    assert!(f.backend.send(r#"{"id":1,"cmd":"status"}"#).is_ok());
}
