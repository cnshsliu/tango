//! End to end: a one-shot model switch. A prompt sent with `oneShotModel` runs its round on
//! the named model (or a `groups` name), reports that model, then the session is back on its
//! own model. The resolved model is remembered (`lastOneShotModel`) across a restart; an
//! unknown model warns and runs the prompt on the session model.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

/// An OpenAI-compatible endpoint that records every request body and answers "ok".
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
                        break serde_json::from_slice::<Value>(&req[head + 4..]).unwrap_or(Value::Null);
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

fn last_user_text(body: &Value) -> String {
    body["messages"]
        .as_array()
        .and_then(|m| m.iter().rev().find(|m| m["role"] == "user"))
        .map(|m| m["content"].to_string())
        .unwrap_or_default()
}

struct Srv {
    child: Child,
    stdin: ChildStdin,
    frames: Arc<Mutex<Vec<Value>>>,
    wake: mpsc::Receiver<()>,
    next: u64,
    seen: usize,
}

impl Drop for Srv {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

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

fn start(home: &std::path::Path, resume: Option<&str>) -> Srv {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tango-serve"));
    cmd.arg("--cwd")
        .arg(home)
        .args(["-m", "mock/a"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("TANGO_HOME", home)
        .env("TANGO_MODE", "auto")
        .env_remove("TANGO_RESUME")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    platform_env(&mut cmd);
    if let Some(id) = resume {
        cmd.env("TANGO_RESUME", id);
    }
    let mut child = cmd.spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let frames = Arc::new(Mutex::new(Vec::new()));
    let (tx, wake) = mpsc::channel::<()>();
    let shared = frames.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                shared.lock().unwrap().push(v);
                let _ = tx.send(());
            }
        }
    });
    Srv { child, stdin, frames, wake, next: 1, seen: 0 }
}

impl Srv {
    fn wait(&mut self, pred: impl Fn(&Value) -> bool, what: &str) -> Value {
        loop {
            {
                let frames = self.frames.lock().unwrap();
                while self.seen < frames.len() {
                    let v = frames[self.seen].clone();
                    self.seen += 1;
                    if pred(&v) {
                        return v;
                    }
                }
            }
            if self.wake.recv_timeout(Duration::from_secs(20)).is_err() {
                panic!("timed out waiting for {what}");
            }
        }
    }

    fn send(&mut self, mut cmd: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        cmd["id"] = json!(id);
        writeln!(self.stdin, "{cmd}").unwrap();
        self.stdin.flush().unwrap();
        id
    }

    /// Send a prompt, wait for its result, and return every frame its turn produced
    /// (notice / turn_end included).
    fn prompt(&mut self, cmd: Value) -> (Value, Vec<Value>) {
        let id = self.send(cmd);
        let mut out = Vec::new();
        loop {
            let v = self.wait(|v| true, "frame");
            let done = v["type"] == "result" && v["id"] == json!(id);
            out.push(v);
            if done {
                return (out.last().unwrap().clone(), out);
            }
        }
    }
}

#[test]
fn one_shot_model_switches_one_prompt_and_restores_the_session() {
    let home = std::env::temp_dir().join(format!("tango-oneshot-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let a_bodies = Arc::new(Mutex::new(Vec::new()));
    let b_bodies = Arc::new(Mutex::new(Vec::new()));
    let models = json!([
        {"id": "mock/a", "provider": "mock", "model": "mock", "api": "openai-completions",
         "baseUrl": fake_model(a_bodies.clone()), "apiKey": "k", "contextWindow": 128000, "retries": 0},
        {"id": "mock/b", "provider": "mock", "model": "mock", "api": "openai-completions",
         "baseUrl": fake_model(b_bodies.clone()), "apiKey": "k", "contextWindow": 128000, "retries": 0}
    ]);
    std::fs::write(home.join("models.json"), models.to_string()).unwrap();
    let cfg = json!({
        "model": "mock/a",
        "groups": {"smart": ["mock/b"], "fast": ["mock/b"]},
        "predictNext": false, "warming": false, "snapshotAsk": false,
        "language": "en", "mcpServers": {}, "hooks": {}
    });
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();

    let mut srv = start(&home, None);
    let hello = srv.wait(|v| v["type"] == "hello", "hello");
    let session = hello["sessionId"].as_str().unwrap().to_string();
    assert_eq!(hello["model"], "mock/a");

    // 1. an explicit model id: this prompt runs on mock/b, the turn says so, and the
    //    next model (`model`) is the session's own mock/a.
    let (result, frames) = srv.prompt(json!({"cmd": "prompt", "text": "first", "oneShotModel": "mock/b"}));
    assert_eq!(result["ok"], true, "{result}");
    let notice = frames.iter().find(|f| f["type"] == "notice" && f["oneShotModel"] == "mock/b").expect("one-shot notice");
    assert!(notice["text"].as_str().unwrap().contains("mock/b"), "{notice}");
    let end = frames.iter().find(|f| f["type"] == "turn_end" && f["main"] != false).expect("turn_end");
    assert_eq!(end["modelId"], "mock/b", "{end}");
    assert_eq!(end["model"], "mock/a", "{end}");
    assert!(a_bodies.lock().unwrap().is_empty());
    assert_eq!(b_bodies.lock().unwrap().len(), 1);
    assert!(last_user_text(&b_bodies.lock().unwrap()[0]).contains("first"));

    // config's model is untouched; the last one-shot model is recorded
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap()).unwrap();
    assert_eq!(saved["model"], "mock/a");
    assert_eq!(saved["lastOneShotModel"], "mock/b");

    // 2. the next prompt (no switch) runs on the session model again
    let (result, frames) = srv.prompt(json!({"cmd": "prompt", "text": "second"}));
    assert_eq!(result["ok"], true, "{result}");
    let end = frames.iter().find(|f| f["type"] == "turn_end" && f["main"] != false).expect("turn_end");
    assert_eq!(end["modelId"], "mock/a", "{end}");
    assert_eq!(a_bodies.lock().unwrap().len(), 1);
    assert_eq!(b_bodies.lock().unwrap().len(), 1);

    // 3. a groups name resolves to the group's first model
    let (result, frames) = srv.prompt(json!({"cmd": "prompt", "text": "third", "oneShotModel": "smart"}));
    assert_eq!(result["ok"], true, "{result}");
    assert!(frames.iter().any(|f| f["type"] == "notice" && f["oneShotModel"] == "mock/b"), "{frames:?}");
    assert_eq!(b_bodies.lock().unwrap().len(), 2);

    // 4. an unknown model warns and runs the prompt on the session model
    let (result, frames) = srv.prompt(json!({"cmd": "prompt", "text": "fourth", "oneShotModel": "nope/missing"}));
    assert_eq!(result["ok"], true, "{result}");
    assert!(frames.iter().any(|f| f["type"] == "notice" && f["text"].as_str().unwrap_or("").contains("nope/missing")), "{frames:?}");
    assert_eq!(a_bodies.lock().unwrap().len(), 2, "the prompt ran on the session model");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap()).unwrap();
    assert_eq!(saved["lastOneShotModel"], "mock/b", "a failed switch leaves the memory alone");

    // 5. /restart (a fresh serve resuming the session) still knows the last one-shot model
    drop(srv);
    let mut again = start(&home, Some(&session));
    let hello = again.wait(|v| v["type"] == "hello", "hello");
    assert_eq!(hello["model"], "mock/a");
    assert_eq!(hello["lastOneShotModel"], "mock/b");
    let _ = std::fs::remove_dir_all(&home);
}
