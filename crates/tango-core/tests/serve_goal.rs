//! End to end: a goal set in one serve is there in the next one that resumes the session —
//! the text, the round cap and the paused state (/restart and quit-then-resume both reopen the
//! session in a new serve). An interrupt stops the round but keeps the goal; /goal off ends it.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

struct Serve {
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<Value>,
    next: u64,
    session: String,
    hello: Value,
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
        // the caller may itself be a tango session: its own TANGO_RESUME would be read as this
        // child's, and no session by that name exists in the test's home
        .env_remove("TANGO_RESUME")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(id) = resume {
        cmd.env("TANGO_RESUME", id);
    }
    platform_env(&mut cmd);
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

/// An OpenAI-compatible endpoint that ends every turn with "ok". The test makes one turn so the
/// session holds content: an empty session is removed on exit and cannot be resumed.
/// The goal's done-check ("目标是否已达成？") is answered NO, so a finished turn auto-continues,
/// and `hits` counts the requests: the test can tell a continuation from silence.
fn fake_model_counting(hits: Arc<AtomicUsize>) -> String {
    use std::io::Read;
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
            hits.fetch_add(1, Ordering::SeqCst);
            let body = String::from_utf8_lossy(&req).into_owned();
            // which request this is: the last user message decides (the history holds older ones)
            let last_user = body.rsplit("\"role\":\"user\"").next().unwrap_or("").to_string();
            // a prompt that says "slow" waits, so a test can interrupt it mid-turn
            if last_user.contains("slow") {
                std::thread::sleep(Duration::from_secs(3));
            }
            // the goal's done-check: not yet — so a finished turn continues on its own
            let answer = if last_user.contains("route-probe") {
                if body.contains("# Flow decide") && body.contains("model: fast|smart|keep")
                    && body.contains("\"enable_thinking\":false") && !body.contains("\"thinking_budget\":") {
                    "plan: no\neffort: up\nmodel: smart"
                } else if body.contains("\"model\":\"smart\"") && body.contains("\"reasoning_effort\":\"high\"") {
                    "smart-high-executed"
                } else { "normal-execution" }
            } else if last_user.contains("auto-effort-probe") {
                if body.contains("# Flow decide") {
                    "plan: no\neffort: up"
                } else if body.contains("\"reasoning_effort\":\"high\"") {
                    "raised-for-execution"
                } else {
                    "baseline-execution"
                }
            } else if last_user.contains("目标是否已达成") {
                "NO"
            } else if last_user.contains("suggest-next-test") {
                "检查完成。**我建议**先跑一次回归测试。"
            } else {
                "ok"
            };
            let chunk = json!({"choices": [{"delta": {"content": answer}, "finish_reason": "stop"}]});
            let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    format!("http://{addr}/v1")
}

fn home() -> PathBuf {
    home_counting("restart", Arc::new(AtomicUsize::new(0)))
}

/// A tango home of its own per test (tests run in parallel), its model requests counted in `hits`.
fn home_counting(tag: &str, hits: Arc<AtomicUsize>) -> PathBuf {
    let h = std::env::temp_dir().join(format!("tango-goal-e2e-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&h);
    std::fs::create_dir_all(&h).unwrap();
    let model = json!([{"id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
        "baseUrl": fake_model_counting(hits), "apiKey": "k", "contextWindow": 128000, "retries": 0}]);
    std::fs::write(h.join("models.json"), model.to_string()).unwrap();
    let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false, "snapshotAsk": false,
        "language": "en", "mcpServers": {}, "hooks": {}});
    std::fs::write(h.join("config.json"), cfg.to_string()).unwrap();
    h
}

#[test]
fn cut_context_starts_the_next_request_after_the_selected_message() {
    let h = home_counting("cut-context", Arc::new(AtomicUsize::new(0)));
    let mut s = start(&h, None);
    writeln!(s.stdin, "{}", json!({"id": 101, "cmd": "prompt", "text": "old context"})).unwrap();
    assert_eq!(s.wait(|v| v["type"] == "result" && v["id"] == json!(101), "prompt result")["ok"], true);
    writeln!(s.stdin, "{}", json!({"id": 102, "cmd": "prompt", "text": "keep this"})).unwrap();
    assert_eq!(s.wait(|v| v["type"] == "result" && v["id"] == json!(102), "prompt result")["ok"], true);
    let keep = {
        let r = s.cmd(json!({"cmd":"timeline"}));
        r["data"]["nodes"].as_array().unwrap().iter()
            .find(|n| n["firstLine"] == "keep this").unwrap()["entryIndex"].as_u64().unwrap()
    };
    let cut = s.cmd(json!({"cmd":"cut_context", "entryIndex": keep}));
    assert_eq!(cut["ok"], true, "{cut}");
    assert!(cut["data"]["droppedCount"].as_u64().unwrap() >= 2, "{cut}");
    assert_eq!(cut["data"]["entryIndex"].as_u64(), Some(keep));
    let log = std::fs::read_to_string(h.join("sessions").join(format!("{}.jsonl", s.session))).unwrap();
    assert!(log.contains("\"kind\":\"context_cut\"") && log.contains("old context"), "{log}");
    writeln!(s.stdin, "{}", json!({"id": 103, "cmd": "prompt", "text": "after cut"})).unwrap();
    assert_eq!(s.wait(|v| v["type"] == "result" && v["id"] == json!(103), "prompt result")["ok"], true);
    s.shutdown();
}

#[test]
fn accepting_a_discussion_restores_and_announces_the_live_permission() {
    let h = home_counting("discuss", Arc::new(AtomicUsize::new(0)));
    let mut s = start(&h, None);
    let on = s.cmd(json!({"cmd":"discuss", "on":"on", "text":"discuss the change"}));
    assert_eq!(on["data"]["mode"], "readonly");
    assert_eq!(on["data"]["modeBefore"], "auto");
    assert_eq!(s.cmd(json!({"cmd":"prompt", "text":"discuss the change"}))["ok"], true);

    // The confirm row is an ordinary prompt. Its state notice must arrive before the execution
    // turn's result so every client can leave read-only and clear the discussion badge.
    s.next += 1;
    let id = s.next;
    writeln!(s.stdin, "{}", json!({"id":id, "cmd":"prompt", "text":"Understood — go ahead"})).unwrap();
    let notice = s.wait(
        |v| v["type"] == "notice" && v["discuss"] == json!(false),
        "discussion-end state notice",
    );
    assert_eq!(notice["mode"], "auto");
    assert_eq!(notice["model"], "mock/mock");
    assert_eq!(notice["effort"], "off");
    assert_eq!(s.wait(|v| v["type"] == "result" && v["id"] == json!(id), "execution result")["ok"], true);
    let status = s.cmd(json!({"cmd":"status"}));
    assert_eq!(status["data"]["mode"], "auto", "the execution permission really was restored");
    s.shutdown();
}

#[test]
fn judge_log_matches_only_flow_and_local_prediction_uses_no_mock_hits() {
    let session_hits = Arc::new(AtomicUsize::new(0));
    let fast_hits = Arc::new(AtomicUsize::new(0));
    let h = home_counting("judge", session_hits.clone());
    let path = h.join("models.json");
    let mut models: Vec<Value> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut fast = models[0].clone();
    fast["id"] = json!("mock/fast");
    fast["model"] = json!("qwen3.8-flash");
    fast["thinkingBudget"] = json!(2048);
    fast["baseUrl"] = json!(fake_model_counting(fast_hits.clone()));
    models.push(fast);
    std::fs::write(path, serde_json::to_vec(&models).unwrap()).unwrap();
    let cfg = json!({"groups":{"fast":["mock/fast"]}, "predictNext":true,
        "warming":false, "snapshotAsk":false});
    std::fs::write(h.join("config.json"), cfg.to_string()).unwrap();
    let mut s = start(&h, None);
    let log = h.join("sessions").join(format!("{}.jsonl", s.session));
    assert_eq!(s.cmd(json!({"cmd":"flow", "on":"on"}))["ok"], true);
    s.next += 1;
    writeln!(s.stdin, "{}", json!({"id":s.next,"cmd":"prompt", "text":"suggest-next-test"})).unwrap();
    let judge = s.wait(|v| v["type"] == "turn_end", "flow judgment");
    assert_eq!(judge["main"], false);
    assert_eq!(judge["modelId"], "mock/fast");
    let answer = s.wait(|v| v["type"] == "turn_end", "main request");
    assert_eq!(answer["main"], true);
    assert_eq!(answer["modelId"], "mock/mock");
    assert!(answer["seconds"].as_f64().unwrap() > 0.0);
    let result = s.wait(|v| v["type"] == "result" && v["id"] == s.next, "prompt result");
    assert_eq!(result["ok"], true);
    let prediction = s.wait(|v| v["type"] == "predict", "prediction");
    assert_eq!(prediction["options"], json!(["Go ahead with your suggestion"]));
    s.shutdown();
    assert_eq!(fast_hits.load(Ordering::SeqCst), 1, "only the flow classifier uses fast");
    assert_eq!(session_hits.load(Ordering::SeqCst), 1, "only the main turn uses the session model");
    let judges: Vec<Value> = std::fs::read_to_string(log).unwrap().lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|e| e["kind"] == "judge").collect();
    assert_eq!(judges.len(), 1, "only the flow check logs a judge; local prediction makes no request");
    assert_eq!(judges[0]["purpose"], "flow");
    assert_eq!(judges[0]["modelId"], "mock/fast");
    assert_eq!(judges[0]["route"], "fast");
    assert_eq!(judges[0]["status"], "ok");
    assert!(!judges.iter().any(|e| e["purpose"] == "predict"));
    let _ = std::fs::remove_dir_all(h);
}

#[test]
fn auto_model_borrows_smart_for_one_prompt_and_resumes_the_policy() {
    let fast = Arc::new(AtomicUsize::new(0));
    let smart = Arc::new(AtomicUsize::new(0));
    let h = home_counting("auto-model", fast.clone());
    let path = h.join("models.json");
    let mut models: Vec<Value> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut strong = models[0].clone();
    models[0]["model"] = json!("qwen3.8-flash");
    models[0]["thinkingBudget"] = json!(2048);
    strong["id"] = json!("mock/smart");
    strong["model"] = json!("smart");
    strong["baseUrl"] = json!(fake_model_counting(smart.clone()));
    models.push(strong);
    std::fs::write(path, serde_json::to_vec(&models).unwrap()).unwrap();
    let cfg = json!({"groups":{"fast":["mock/mock"],"smart":["mock/smart"]},
        "efforts":{"mock/mock":"low","mock/smart":"medium"},"predictNext":false,"warming":false});
    std::fs::write(h.join("config.json"), cfg.to_string()).unwrap();
    let mut s = start(&h, None);
    let id = s.session.clone();
    let r = s.cmd(json!({"cmd":"flow","on":"auto model"}));
    assert_eq!(r["data"]["level"], "auto-model", "{r}");
    assert_eq!(s.cmd(json!({"cmd":"prompt","text":"route-probe"}))["ok"], true);
    let log = std::fs::read_to_string(h.join("sessions").join(format!("{id}.jsonl"))).unwrap();
    assert!(log.contains("smart-high-executed"), "{log}");
    let rows: Vec<Value> = log.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let judge = rows.iter().find(|e| e["kind"] == "judge").unwrap();
    assert_eq!(judge["model"], "smart");
    assert_eq!(judge["modelId"], "mock/mock");
    assert_eq!(fast.load(Ordering::SeqCst), 1);
    assert_eq!(smart.load(Ordering::SeqCst), 1);
    assert_eq!(s.cmd(json!({"cmd":"status"}))["data"]["model"], "mock/mock");
    s.shutdown();
    let s = start(&h, Some(&id));
    assert_eq!(s.hello["flowLevel"], "auto-model");
    assert_eq!(s.hello["model"], "mock/mock");
    assert_eq!(s.hello["flow"], true);
    s.shutdown();
    assert_eq!(std::fs::read_to_string(h.join("config.json")).unwrap(), cfg.to_string());
    let _ = std::fs::remove_dir_all(h);
}

#[test]
fn auto_effort_alias_and_resume_preserve_legacy_flow_bit() {
    let h = home_counting("auto-effort", Arc::new(AtomicUsize::new(0)));
    let mut s = start(&h, None);
    let id = s.session.clone();
    for arg in ["auto", "auto effort"] {
        let r = s.cmd(json!({"cmd":"flow","on":arg}));
        assert_eq!(r["data"]["level"], "auto", "{r}");
        assert_eq!(r["data"]["on"], true);
    }
    assert_eq!(s.cmd(json!({"cmd":"flow","on":"auto unknown"}))["ok"], false);
    assert_eq!(s.cmd(json!({"cmd":"flow"}))["data"]["level"], "auto");
    let config_before = std::fs::read(h.join("config.json")).unwrap();
    let prompt = json!({"cmd":"prompt","text":"auto-effort-probe"});
    assert_eq!(s.cmd(prompt.clone())["ok"], true);
    let log = h.join("sessions").join(format!("{id}.jsonl"));
    let transcript = std::fs::read_to_string(&log).unwrap();
    assert!(transcript.contains("raised-for-execution"), "{transcript}");
    assert_eq!(transcript.matches("\"kind\":\"gear\"").count(), 1);
    assert_eq!(std::fs::read(h.join("config.json")).unwrap(), config_before);
    s.shutdown();
    let mut s = start(&h, Some(&id));
    assert_eq!(s.hello["flow"], true);
    assert_eq!(s.hello["flowLevel"], "auto");
    assert_eq!(s.cmd(json!({"cmd":"flow","on":"on"}))["data"]["level"], "on");
    assert_eq!(s.cmd(prompt)["ok"], true);
    assert!(std::fs::read_to_string(log).unwrap().contains("baseline-execution"));
    assert_eq!(s.cmd(json!({"cmd":"flow","on":"off"}))["data"]["on"], false);
    s.shutdown();
    let _ = std::fs::remove_dir_all(h);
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
    s.cmd(json!({"cmd": "goal", "op": "pause"})); // no continuation while this serve closes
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

/// Collect frames for `ms`: what serve did on its own after a turn ended.
fn drain(s: &Serve, ms: u64) -> Vec<Value> {
    let mut out = Vec::new();
    let t = std::time::Instant::now();
    while t.elapsed() < Duration::from_millis(ms) {
        if let Ok(v) = s.rx.recv_timeout(Duration::from_millis(50)) {
            out.push(v);
        }
    }
    out
}

/// A turn that ends on its own auto-continues toward an unmet goal; one ended by an interrupt
/// does not — no done-check request, no continuation prompt — and the goal is still set.
/// The first half is the control: it proves the fake model and the request count can see a
/// continuation, so the second half's silence means something.
#[test]
fn an_interrupted_turn_does_not_auto_continue_but_a_finished_one_does() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = home_counting("continue", hits.clone());
    let mut s = start(&h, None);
    s.cmd(json!({"cmd": "goal", "text": "ship the release"}));

    // control: a turn that finishes → the done-check says NO → an auto-continuation turn runs
    let before = hits.load(Ordering::SeqCst);
    let r = s.cmd(json!({"cmd": "prompt", "text": "hello"}));
    assert_eq!(r["ok"], true, "{r}");
    let after = drain(&s, 1500);
    let said = after.iter().any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("auto-continue"));
    assert!(said, "a finished turn announces its continuation: {after:?}");
    // the turn, its done-check, the continuation (and that one's own done-check …)
    assert!(hits.load(Ordering::SeqCst) - before >= 3, "turn + done-check + continuation: {}", hits.load(Ordering::SeqCst) - before);
    s.cmd(json!({"cmd": "goal", "op": "pause"}));
    let _ = drain(&s, 800); // let a continuation already under way end
    s.cmd(json!({"cmd": "goal", "op": "resume"}));

    // the case under test: Ctrl+C mid-turn → the round stops, and nothing follows it
    s.next += 1;
    let turn = s.next;
    writeln!(s.stdin, "{}", json!({"id": turn, "cmd": "prompt", "text": "slow hello"})).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let before = hits.load(Ordering::SeqCst);
    writeln!(s.stdin, "{}", json!({"cmd": "interrupt"})).unwrap();
    s.wait(|v| v["type"] == "result" && v["id"] == json!(turn), "the interrupted turn's end");
    let after = drain(&s, 1500);
    assert_eq!(hits.load(Ordering::SeqCst), before, "no request after the interrupt (no done-check, no continuation)");
    assert!(!after.iter().any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("auto-continue")), "{after:?}");
    assert_eq!(s.goal()["goal"], "ship the release", "the goal is still set");
    s.cmd(json!({"cmd": "goal", "op": "off"}));
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}
