//! End to end: a goal set in one serve is there in the next one that resumes the session —
//! the text, the round cap and the paused state (/restart and quit-then-resume both reopen the
//! session in a new serve). An interrupt stops the round but keeps the goal; /goal off ends it.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

struct Serve {
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<Value>,
    next: u64,
    session: String,
    hello: Value,
}

fn start(home: &Path, resume: Option<&str>) -> Serve {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tango-serve"));
    cmd.arg("--cwd")
        .arg(home)
        .args(["-m", "mock/mock"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("TANGO_HOME", home)
        .env("TANGO_MODE", "auto")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(id) = resume {
        cmd.env("TANGO_RESUME", id);
    }
    let mut child = cmd.spawn().unwrap();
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
    let mut s = Serve { child, stdin, rx, next: 0, session: String::new(), hello: Value::Null };
    let hello = s.wait(|v| v["type"] == "hello", "hello");
    s.session = hello["sessionId"].as_str().unwrap().to_string();
    s.hello = hello;
    s
}

impl Serve {
    fn wait(&self, mut is: impl FnMut(&Value) -> bool, what: &str) -> Value {
        loop {
            let v = self
                .rx
                .recv_timeout(Duration::from_secs(20))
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

    fn goal(&mut self) -> Value {
        self.cmd(json!({"cmd": "goal"}))["data"].clone()
    }

    /// what /exit and /restart send before the TUI lets the serve go
    fn shutdown(mut self) {
        self.cmd(json!({"cmd": "shutdown", "reason": "exit"}));
        let _ = self.child.wait();
    }
}

/// An OpenAI-compatible endpoint that ends every turn with "ok". The test makes one turn so the
/// session holds content: an empty session is removed on exit and cannot be resumed.
fn fake_model() -> String {
    use std::io::Read;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let Ok(mut s) = s else { break };
            std::thread::spawn(move || {
            let mut req = Vec::new();
            let mut buf = [0u8; 65536];
            while let Ok(k) = s.read(&mut buf) {
                if k == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..k]);
                let t = String::from_utf8_lossy(&req).into_owned();
                let Some(head) = t.find("\r\n\r\n") else { continue };
                let len = t[..head]
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                    .unwrap_or(0);
                if req.len() - head - 4 >= len {
                    break;
                }
            }
            // a prompt that says "slow" waits, so a test can interrupt it mid-turn
            if String::from_utf8_lossy(&req).contains("slow") {
                std::thread::sleep(Duration::from_secs(3));
            }
            let chunk = json!({"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]});
            let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    format!("http://{addr}/v1")
}

fn home() -> PathBuf {
    let h = std::env::temp_dir().join(format!("tango-goal-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&h);
    std::fs::create_dir_all(&h).unwrap();
    let model = json!([{"id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
        "baseUrl": fake_model(), "apiKey": "k", "contextWindow": 128000, "retries": 0}]);
    std::fs::write(h.join("models.json"), model.to_string()).unwrap();
    let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false, "snapshotAsk": false,
        "language": "en", "mcpServers": {}, "hooks": {}});
    std::fs::write(h.join("config.json"), cfg.to_string()).unwrap();
    h
}

#[test]
fn a_goal_is_still_there_after_a_restart_or_a_quit_and_resume() {
    let h = home();
    let mut s = start(&h, None);
    let sid = s.session.clone();
    s.cmd(json!({"cmd": "goal", "text": "ship the release"}));
    s.cmd(json!({"cmd": "goal", "text": "max 5"}));
    s.cmd(json!({"cmd": "goal", "op": "pause"})); // so the turn below does not auto-continue
    let r = s.cmd(json!({"cmd": "prompt", "text": "hi"}));
    assert_eq!(r["ok"], true, "{r}");
    s.cmd(json!({"cmd": "goal", "op": "resume"}));
    s.shutdown();

    let mut s = start(&h, Some(&sid));
    assert_eq!(s.session, sid, "the same session reopened");
    let g = s.goal();
    assert_eq!((g["goal"].as_str(), g["maxRounds"].as_u64(), g["paused"].as_bool()), (Some("ship the release"), Some(5), Some(false)), "{g}");

    // a pause is kept across the restart, and so is the resume after it
    s.cmd(json!({"cmd": "goal", "op": "pause"}));
    s.shutdown();
    let mut s = start(&h, Some(&sid));
    assert_eq!(s.goal()["paused"], true, "paused before the restart, paused after");
    s.cmd(json!({"cmd": "goal", "op": "resume"}));
    s.shutdown();
    let mut s = start(&h, Some(&sid));
    let g = s.goal();
    assert_eq!((g["goal"].as_str(), g["paused"].as_bool()), (Some("ship the release"), Some(false)), "{g}");

    // an interrupt (Ctrl+C / Esc) mid-turn stops the round, not the goal: it is still set, no
    // auto-continuation starts, and a resume keeps it — /goal off is how a goal ends
    s.next += 1;
    let turn = s.next;
    writeln!(s.stdin, "{}", json!({"id": turn, "cmd": "prompt", "text": "slow hello"})).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    writeln!(s.stdin, "{}", json!({"cmd": "interrupt"})).unwrap();
    s.wait(|v| v["type"] == "result" && v["id"] == json!(turn), "the interrupted turn's end");
    assert_eq!(s.goal()["goal"], "ship the release", "the goal outlives an interrupt");
    // give a wrongly started auto-continuation time to show itself
    let t = std::time::Instant::now();
    while t.elapsed() < Duration::from_secs(2) {
        if let Ok(v) = s.rx.recv_timeout(Duration::from_millis(100)) {
            let text = v["text"].as_str().unwrap_or("");
            assert!(!text.contains("auto-continue"), "an interrupted round must not continue: {v}");
        }
    }
    s.shutdown();
    let mut s = start(&h, Some(&sid));
    assert_eq!(s.goal()["goal"], "ship the release", "and a resume after it");
    // the hello frame names it, so the client shows the ●goal badge from the first frame
    assert_eq!(s.hello["goal"], "ship the release", "hello carries the goal");
    s.cmd(json!({"cmd": "goal", "op": "off"}));
    s.shutdown();
    let mut s = start(&h, Some(&sid));
    assert!(s.goal()["goal"].is_null(), "/goal off ends it, across a resume too");
    assert!(s.hello.get("goal").is_none(), "no goal, no field: {}", s.hello["goal"]);
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}
