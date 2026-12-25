//! End to end: the wait guard, through a real serve and a real `bash`.
//!
//! A turn that spends its time in `sleep` gets a `[wait guard]` note in its conversation, and a
//! turn past its budget is stopped with a note that says so — the two things a model cannot see
//! for itself (the wall clock) and does not always choose to respect (a poll that has become the
//! plan). The model here asks for one `sleep 2` and then answers; nothing is mocked but the
//! endpoint.
//!
//! Unix only: the tool waits with `sleep`, and the bash tool is PowerShell on Windows.
#![cfg(unix)]
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

struct Serve {
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<Value>,
    next: u64,
    session: String,
}

fn start(home: &Path) -> Serve {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tango-serve"))
        .arg("--cwd")
        .arg(home)
        .args(["-m", "mock/mock"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("TANGO_HOME", home)
        .env("TANGO_MODE", "auto")
        // the test may itself run inside a tango session: its exports are not this child's
        .env_remove("TANGO_RESUME")
        .env_remove("TANGO_MODEL")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                let _ = tx.send(v);
            }
        }
    });
    let mut s = Serve { child, stdin, rx, next: 0, session: String::new() };
    let hello = s.wait(|v| v["type"] == "hello", "hello");
    s.session = hello["sessionId"].as_str().unwrap().to_string();
    s
}

impl Serve {
    fn wait(&self, mut is: impl FnMut(&Value) -> bool, what: &str) -> Value {
        loop {
            let v = self
                .rx
                .recv_timeout(Duration::from_secs(30))
                .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
            if is(&v) {
                return v;
            }
        }
    }

    fn cmd(&mut self, mut c: Value) -> Value {
        self.next += 1;
        let id = self.next;
        c["id"] = json!(id);
        writeln!(self.stdin, "{c}").unwrap();
        self.wait(|v| v["type"] == "result" && v["id"] == json!(id), "a result")
    }

    /// The turn's own end: a result whose id is the prompt's.
    fn prompt(&mut self, text: &str) -> Value {
        self.next += 1;
        let id = self.next;
        writeln!(self.stdin, "{}", json!({"id": id, "cmd": "prompt", "text": text})).unwrap();
        self.wait(|v| v["type"] == "result" && v["id"] == json!(id), "the prompt's result")
    }

    fn shutdown(mut self) {
        let _ = writeln!(self.stdin, "{}", json!({"cmd": "shutdown", "reason": "exit"}));
        let _ = self.child.wait();
    }
}

impl Drop for Serve {
    fn drop(&mut self) {
        // normal shutdown() already waited: never signal a pid that was reaped
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// An OpenAI-compatible endpoint: the first request asks for `sleep 2` in bash, every request
/// after that answers "done". `hits` counts the model round trips.
fn fake_model(hits: Arc<AtomicUsize>) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let Ok(mut s) = s else { break };
            let hits = hits.clone();
            std::thread::spawn(move || {
                let mut req = Vec::new();
                let mut buf = [0u8; 65536];
                while let Ok(k) = s.read(&mut buf) {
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
                let body_text = String::from_utf8_lossy(&req).into_owned();
                let (delta, finish) = if body_text.contains("start it") && !body_text.contains("started p") {
                    // the first request of the "start it" prompt: launch a background process
                    (json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "bash", "arguments": json!({"command": "sleep 2", "background": true}).to_string()}}]}), "tool_calls")
                } else if body_text.contains("start it") {
                    (json!({"content": "started"}), "stop")
                } else if hits.fetch_add(1, Ordering::SeqCst) == 0 {
                    (json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "bash", "arguments": json!({"command": "sleep 2", "timeout": 2400}).to_string()}}]}), "tool_calls")
                } else {
                    (json!({"content": "done"}), "stop")
                };
                let chunk = json!({"choices": [{"delta": delta, "finish_reason": finish}]});
                let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    format!("http://{addr}/v1")
}

fn home(tag: &str, guard: Value, hits: Arc<AtomicUsize>) -> PathBuf {
    let h = std::env::temp_dir().join(format!("tango-wait-e2e-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&h);
    std::fs::create_dir_all(&h).unwrap();
    let model = json!([{"id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
        "baseUrl": fake_model(hits), "apiKey": "k", "contextWindow": 128000, "retries": 0}]);
    std::fs::write(h.join("models.json"), model.to_string()).unwrap();
    let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false, "snapshotAsk": false,
        "language": "en", "mcpServers": {}, "hooks": {}, "waitGuard": guard});
    std::fs::write(h.join("config.json"), cfg.to_string()).unwrap();
    h
}

#[test]
fn a_sleeping_turn_is_told_where_the_wait_belongs() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = home("note", json!({"sleepSeconds": 1, "minutes": 0, "repeats": 0, "turnMinutes": 0}), hits.clone());
    let mut s = start(&h);
    let r = s.prompt("wait for it");
    assert_eq!(r["ok"], true, "{r}");
    let items = s.cmd(json!({"cmd": "history"}))["data"]["items"].clone();
    let items = items.as_array().unwrap();
    let note = items
        .iter()
        .find(|i| i["text"].as_str().is_some_and(|t| t.contains("[wait guard]")))
        .unwrap_or_else(|| panic!("the guard spoke: {items:?}"));
    assert!(note["text"].as_str().unwrap().contains("background"), "{note}");
    assert_eq!(hits.load(Ordering::SeqCst), 2, "the turn still finished normally");
    s.shutdown();
}

/// A single call that would outlive the budget — the CI wait, `timeout: 2400` — is killed at
/// the budget and the output tells the model so. Before this, the loop's look at the clock
/// only ever happened between calls, so one call could hold the turn for as long as it asked.
#[test]
fn a_tool_is_killed_at_the_turn_s_deadline() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = home("deadline", json!({"sleepSeconds": 0, "minutes": 0, "repeats": 0, "turnMinutes": 0.02}), hits.clone());
    let mut s = start(&h);
    let t0 = std::time::Instant::now();
    let r = s.prompt("wait for CI");
    let took = t0.elapsed();
    assert_eq!(r["ok"], true, "{r}");
    // 0.02 min = 1.2 s; the tool asked for `sleep 2` with a 30 s timeout: the deadline, not
    // the timeout, ended it, and the turn ended with it (one model round trip)
    assert!(took < Duration::from_secs(4), "the deadline cut the call: {took:?}");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "the model was not asked again");
    let items = s.cmd(json!({"cmd": "history"}))["data"]["items"].clone();
    let text = serde_json::to_string(&items).unwrap();
    assert!(text.contains("time budget ran out"), "the tool says why it was killed: {text}");
    assert!(text.contains("stops here"), "and the turn ends with the guard's note: {text}");
    s.shutdown();
}

/// The loop closed the other way: a background process is started, the turn ends at once,
/// the process ends on its own — and the *next* prompt is told what became of it, before the
/// user's message, without the model asking.
#[test]
fn a_background_process_result_is_told_at_the_next_prompt() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = home("bgresult", json!({"sleepSeconds": 0, "minutes": 0, "repeats": 0, "turnMinutes": 0}), hits.clone());
    let mut s = start(&h);
    let r = s.prompt("start it");
    assert_eq!(r["ok"], true, "{r}");
    // the turn returned at once (the 2 s grace is part of the background call), the process
    // is still going: wait for it to end on its own
    std::thread::sleep(Duration::from_millis(2500));
    let r = s.prompt("what became of it?");
    assert_eq!(r["ok"], true, "{r}");
    let items = s.cmd(json!({"cmd": "history"}))["data"]["items"].clone();
    let text = serde_json::to_string(&items).unwrap();
    let note_at = text.find("[background results]").expect("the result was said");
    let ask_at = text.find("what became of it?").expect("the user's message");
    assert!(note_at < ask_at, "said before the question: {text}");
    assert!(text.contains("sleep 2"), "names the process: {text}");
    assert!(text.contains("exit 0"), "and how it ended: {text}");
    // the result was written where a later serve would read it too (under the serve's
    // TANGO_HOME, keyed by the directory the process ran in)
    let cwd = h.to_string_lossy().into_owned();
    let file = tango_core::bgresults::file_under(&h, &cwd);
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(text.contains("sleep 2") && text.contains("\"exit\":0"), "{file:?}: {text}");
    s.shutdown();
}

#[test]
fn scheduled_timeout_child() {
    if std::env::var_os("TANGO_TIMEOUT_TEST").is_none() {
        return;
    }
    assert_eq!(
        std::env::var_os("TANGO_HOME"),
        std::env::var_os("TANGO_TIMEOUT_TEST")
    );
    let run =
        |args: &[&str]| tango_core::cli::run(args.iter().map(|s| s.to_string()).collect(), None);
    assert_eq!(
        run(&["task", "add", "slow", "1h", "wait", "--timeout", "0.02m"]),
        0
    );
    let create = |timeout: Value| {
        let input = json!({"name":"next","every":"1h","prompt":"second","timeoutMinutes":timeout});
        tango_core::toolbox::execute("schedule_create", &input, ".", "test", None, None).unwrap()
    };
    assert_eq!(create(json!("30"))["isError"], true);
    assert_ne!(create(json!(30))["isError"], true);
    let tasks: Value = serde_json::from_slice(&std::fs::read("tasks.json").unwrap()).unwrap();
    assert_eq!(tasks[1]["timeoutMinutes"].as_f64(), Some(30.0));
    assert_ne!(run(&["task", "add", "empty", "1h", "--timeout", "5m"]), 0);
    assert_eq!(run(&["task", "run"]), 0);
}

#[test]
fn a_model_request_is_aborted_at_the_task_deadline() {
    use std::net::TcpListener;
    use std::sync::mpsc;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let _ = tx.send(());
            std::thread::sleep(Duration::from_secs(5));
        }
    });
    let h = std::env::temp_dir().join(format!("tango-task-timeout-worker-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&h);
    std::fs::create_dir_all(&h).unwrap();
    let model = json!([{"id":"mock/mock","provider":"mock","model":"mock","api":"openai-completions","baseUrl":format!("http://{addr}/v1"),"apiKey":"k","contextWindow":128000,"retries":0}]);
    std::fs::write(h.join("models.json"), model.to_string()).unwrap();
    std::fs::write(
        h.join("config.json"),
        r#"{"model":"mock/mock","waitGuard":{"turnMinutes":0},"retries":0}"#,
    )
    .unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .env_clear()
        .env("HOME", &h)
        .env("TANGO_HOME", &h)
        .env("TANGO_TIMEOUT_TEST", &h)
        .env("PATH", "/usr/bin:/bin")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .current_dir(&h)
        .args(["--exact", "scheduled_timeout_child", "--nocapture"]);
    let started = std::time::Instant::now();
    let out = child.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    rx.recv_timeout(Duration::from_secs(2))
        .expect("the request reached the local mock");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "abort interrupts the stalled request"
    );
    let records: Value =
        serde_json::from_slice(&std::fs::read(h.join("task-runs.json")).unwrap()).unwrap();
    assert_eq!(records["slow"]["ok"], false);
    assert_eq!(records["slow"]["timedOut"], true);
    assert!(records.get("next").is_none());
    let _ = std::fs::remove_dir_all(h);
}

#[test]
fn a_turn_past_its_budget_stops_and_says_so() {
    let hits = Arc::new(AtomicUsize::new(0));
    // 0.02 minutes = 1.2 s: the 2 s `sleep` alone is past it
    let h = home("stop", json!({"sleepSeconds": 0, "minutes": 0, "repeats": 0, "turnMinutes": 0.02}), hits.clone());
    let mut s = start(&h);
    let r = s.prompt("wait for it");
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["stopReason"], "stop", "{r}");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "the model was not asked again");
    let items = s.cmd(json!({"cmd": "history"}))["data"]["items"].clone();
    let text = serde_json::to_string(&items).unwrap();
    assert!(text.contains("stops here"), "the turn's last word explains it: {items}");
    assert!(text.contains("continue"));
    s.shutdown();
}
