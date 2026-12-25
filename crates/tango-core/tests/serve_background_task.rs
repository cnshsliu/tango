//! End to end over the real serve protocol: a writable `general` sub-agent can run with
//! `background: true`, and while it works its `task_progress` frames are forwarded to the
//! parent client — carrying `background`, `sessionId`, the parent's `callId`, the run's
//! `taskId`, each step/output/text stage and the redacted full log — before the final report.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

fn read_body(s: &mut std::net::TcpStream) -> Option<Value> {
    let mut req = Vec::new();
    let mut buf = [0u8; 16384];
    loop {
        let n = s.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        req.extend_from_slice(&buf[..n]);
        let head = req.windows(4).position(|w| w == b"\r\n\r\n")?;
        let len: usize = String::from_utf8_lossy(&req[..head])
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")?
                    .trim()
                    .parse()
                    .ok()
            })
            .unwrap_or(0);
        if req.len() >= head + 4 + len {
            return serde_json::from_slice(&req[head + 4..head + 4 + len]).ok();
        }
    }
}

fn sse(s: &mut std::net::TcpStream, deltas: &[Value], finish: &str) {
    let _ = s.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
    );
    for delta in deltas {
        let chunk = json!({"choices": [{"delta": delta, "finish_reason": Value::Null}]});
        let _ = write!(s, "data: {chunk}\n\n");
    }
    let end = json!({"choices": [{"delta": {}, "finish_reason": finish}], "usage": {"prompt_tokens": 5, "completion_tokens": 3}});
    let _ = write!(s, "data: {end}\n\ndata: [DONE]\n\n");
}

fn fake_models() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let Ok(mut s) = s else { break };
            std::thread::spawn(move || {
                let Some(body) = read_body(&mut s) else {
                    return;
                };
                let has_tool_result = body["messages"]
                    .as_array()
                    .is_some_and(|ms| ms.iter().any(|m| m["role"] == "tool"));
                match body["model"].as_str().unwrap_or("") {
                    "parent" => {
                        if has_tool_result {
                            sse(&mut s, &[json!({"content": "PARENT_DONE"})], "stop");
                        } else {
                            let args = json!({
                                "agent": "general",
                                "description": "background build",
                                "prompt": "run the check in the background",
                                "background": true
                            })
                            .to_string();
                            sse(
                                &mut s,
                                &[
                                    json!({"tool_calls":[{"index":0,"id":"call_bg_task","type":"function","function":{"name":"task","arguments":args}}]}),
                                ],
                                "tool_calls",
                            );
                        }
                    }
                    "child" => {
                        if has_tool_result {
                            sse(&mut s, &[json!({"content": "BG_CHILD_FINAL"})], "stop");
                        } else {
                            let cmd = if cfg!(windows) {
                                "Write-Output \"bg-progress-ok\""
                            } else {
                                "printf 'bg-progress-ok\\n'"
                            };
                            let args = json!({"command": cmd}).to_string();
                            sse(
                                &mut s,
                                &[
                                    json!({"reasoning_content": "PRIVATE_BG_THOUGHT_7a3c"}),
                                    json!({"content": "BG_PUBLIC_STAGE_ONE"}),
                                    json!({"tool_calls":[{"index":0,"id":"call_bg_bash","type":"function","function":{"name":"bash","arguments":args}}]}),
                                ],
                                "tool_calls",
                            );
                        }
                    }
                    _ => {}
                }
            });
        }
    });
    format!("http://{addr}/v1")
}

struct Srv {
    child: Child,
    stdin: ChildStdin,
    frames: Arc<Mutex<Vec<Value>>>,
    wake: mpsc::Receiver<()>,
    seen: usize,
    stderr: Arc<Mutex<String>>,
}

impl Drop for Srv {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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
            if self.wake.recv_timeout(Duration::from_secs(45)).is_err() {
                panic!(
                    "timed out waiting for {what}; frames: {:#?}; serve stderr: {}",
                    self.frames.lock().unwrap(),
                    self.stderr.lock().unwrap()
                );
            }
        }
    }
    fn wait_any(&mut self, pred: impl Fn(&Value) -> bool, what: &str) -> Value {
        loop {
            if let Some(v) = self
                .frames
                .lock()
                .unwrap()
                .iter()
                .find(|v| pred(v))
                .cloned()
            {
                return v;
            }
            if self.wake.recv_timeout(Duration::from_secs(45)).is_err() {
                panic!(
                    "timed out waiting for {what}; frames: {:#?}; serve stderr: {}",
                    self.frames.lock().unwrap(),
                    self.stderr.lock().unwrap()
                );
            }
        }
    }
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
fn general_background_task_streams_progress_and_report_over_serve() {
    let home = std::env::temp_dir().join(format!("tango-bg-task-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let url = fake_models();
    let models = json!([
        {"id": "mock/parent", "provider": "mock", "model": "parent", "api": "openai-completions",
         "baseUrl": url, "apiKey": "k", "contextWindow": 128000, "retries": 0},
        {"id": "mock/child", "provider": "mock", "model": "child", "api": "openai-completions",
         "baseUrl": url, "apiKey": "k", "contextWindow": 128000, "retries": 0}
    ]);
    let cfg = json!({
        "model": "mock/parent",
        "roles": {"subagent": "mock/child"},
        "maxTurns": 6,
        "predictNext": false, "warming": false, "snapshotAsk": false,
        "language": "en", "mcpServers": {}, "hooks": {}
    });
    std::fs::write(home.join("models.json"), models.to_string()).unwrap();
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tango-serve"));
    cmd.arg("--cwd")
        .arg(&home)
        .args(["-m", "mock/parent"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home)
        .env("TANGO_HOME", &home)
        .env("TANGO_MODE", "auto")
        .env_remove("TANGO_RESUME")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    platform_env(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let stderr_buf = Arc::new(Mutex::new(String::new()));
    {
        let stderr_buf = stderr_buf.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => stderr_buf.lock().unwrap().push_str(&line),
                }
            }
        });
    }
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
    let mut srv = Srv {
        child,
        stdin,
        frames,
        wake,
        seen: 0,
        stderr: stderr_buf,
    };
    srv.wait(|v| v["type"] == "hello", "hello");
    writeln!(
        srv.stdin,
        "{}",
        json!({"id": 1, "cmd": "prompt", "text": "delegate this in the background"})
    )
    .unwrap();
    srv.stdin.flush().unwrap();

    // The parent turn finishes after its launch receipt; the child keeps going in the background.
    let result = srv.wait(
        |v| v["type"] == "result" && v["id"] == json!(1),
        "prompt result",
    );
    assert_eq!(result["ok"], true, "{result}");
    let finished = srv.wait_any(
        |v| v["type"] == "background" && v["event"] == "finished" && v["item"]["kind"] == "task",
        "background task finished frame",
    );
    assert_eq!(finished["item"]["status"], "done", "{finished}");
    assert_eq!(finished["item"]["title"], "task:general background build");
    let done = finished["item"].clone();
    let sid = done["sessionId"].as_str().unwrap().to_string();

    let frames = srv.frames.lock().unwrap().clone();
    let progress: Vec<&Value> = frames
        .iter()
        .filter(|f| f["type"] == "task_progress" && f["background"] == json!(true))
        .collect();
    let raw = serde_json::to_string(&progress).unwrap();
    assert!(
        !raw.contains("PRIVATE_BG_THOUGHT_7a3c"),
        "private reasoning leaked: {raw}"
    );
    assert!(
        progress.iter().all(|f| f["callId"] == "call_bg_task"),
        "{progress:#?}"
    );
    assert!(
        progress.iter().all(|f| f["taskId"].is_string()),
        "{progress:#?}"
    );
    assert!(
        progress
            .iter()
            .all(|f| f["sessionId"].as_str().is_some_and(|s| !s.is_empty())),
        "every background progress frame names its child session: {progress:#?}"
    );
    let start = progress
        .iter()
        .find(|f| f["kind"] == "start")
        .expect("start frame");
    assert_eq!(start["model"], "mock/child");
    assert_eq!(start["sessionId"], sid.as_str());
    assert_eq!(start["agent"], "general");
    let step = progress
        .iter()
        .find(|f| f["kind"] == "step")
        .expect("step frame");
    assert_eq!(step["tool"], "bash");
    assert!(
        step["log"]
            .as_str()
            .unwrap_or("")
            .contains("bg-progress-ok"),
        "{step}"
    );
    let output = progress
        .iter()
        .find(|f| f["kind"] == "output")
        .expect("output frame");
    assert!(
        output["log"]
            .as_str()
            .unwrap_or("")
            .contains("bg-progress-ok"),
        "{output}"
    );
    let texts: Vec<&str> = progress
        .iter()
        .filter(|f| f["kind"] == "text")
        .filter_map(|f| f["log"].as_str())
        .collect();
    assert!(texts.contains(&"BG_PUBLIC_STAGE_ONE"), "{texts:?}");
    assert!(texts.contains(&"BG_CHILD_FINAL"), "{texts:?}");

    srv.child.kill().ok();
    let _ = srv.child.wait();
    let _ = std::fs::remove_dir_all(&home);
}
