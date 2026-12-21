//! End to end: a clean serve shutdown (`/exit` sends `shutdown reason=exit`) kills the
//! `bash` background processes the session started — nothing may keep running after quit.
//!
//! Unix only: the test checks liveness with `kill(pid, 0)` and the bash tool is PowerShell on
//! Windows.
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
    let s = Serve { child, stdin, rx, next: 0 };
    s.wait(|v| v["type"] == "hello", "hello");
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

/// An OpenAI-compatible endpoint: the first request asks for `sleep 300` in the background,
/// later requests answer "done" (`hits` counts the round trips).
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
                let (delta, finish) = if body_text.contains("started p") {
                    (json!({"content": "done"}), "stop")
                } else if hits.fetch_add(1, Ordering::SeqCst) == 0 {
                    (json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "bash", "arguments": json!({"command": "sleep 300", "background": true}).to_string()}}]}), "tool_calls")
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

fn home(tag: &str, hits: Arc<AtomicUsize>) -> PathBuf {
    let h = std::env::temp_dir().join(format!("tango-exit-bg-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&h);
    std::fs::create_dir_all(&h).unwrap();
    let model = json!([{"id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
        "baseUrl": fake_model(hits), "apiKey": "k", "contextWindow": 128000, "retries": 0}]);
    std::fs::write(h.join("models.json"), model.to_string()).unwrap();
    let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false, "snapshotAsk": false,
        "language": "en", "mcpServers": {}, "hooks": {},
        "waitGuard": {"sleepSeconds": 0, "minutes": 0, "repeats": 0, "turnMinutes": 0}});
    std::fs::write(h.join("config.json"), cfg.to_string()).unwrap();
    h
}

fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

/// The session starts `p1` (`sleep 300`, background) and the serve shuts down cleanly:
/// the background process (and its tree) must be gone.
#[test]
fn a_shutdown_exit_kills_the_sessions_background_processes() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = home("exit", hits.clone());
    let mut s = start(&h);
    let r = s.prompt("start it");
    assert_eq!(r["ok"], true, "{r}");
    let items = s.cmd(json!({"cmd": "history"}))["data"]["items"].clone();
    let text = serde_json::to_string(&items).unwrap();
    let pid = text
        .split("started p1 pid ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse::<i32>().ok())
        .unwrap_or_else(|| panic!("the background pid is named: {text}"));
    assert!(alive(pid), "the background process ({pid}) runs before exit: {text}");
    s.shutdown();
    assert!(
        !alive(pid),
        "the background process ({pid}) must not survive serve shutdown"
    );
    let _ = std::fs::remove_dir_all(&h);
}
