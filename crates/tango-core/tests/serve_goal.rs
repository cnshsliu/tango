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
    fake_model_verdict(hits, "NO", 0)
}

/// The same endpoint with the done-check answering `verdict` (a test steers BLOCKED / STALLED /
/// anything else), optionally after `check_delay` ms — a pause the test can act on while the
/// check is in flight.
fn fake_model_verdict(
    hits: Arc<AtomicUsize>,
    verdict: &'static str,
    check_delay_ms: u64,
) -> String {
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
            let launch_failing_job = last_user.contains("launch-failing-job")
                && !body.contains("tool_call_id");
            if launch_failing_job {
                let args = json!({"command": "exit 3", "background": true}).to_string();
                let chunk = json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "bgfail1", "type": "function", "function": {"name": "bash", "arguments": args}}]}, "finish_reason": "tool_calls"}]});
                let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                return;
            }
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
                if check_delay_ms > 0 {
                    std::thread::sleep(Duration::from_millis(check_delay_ms));
                }
                verdict
            } else if last_user.contains("suggest-next-test") {
                "检查完成。**我建议**先跑一次回归测试。"
            } else {
                "ok"
            };
            let mut chunk = json!({"choices": [{"delta": {"content": answer}, "finish_reason": "stop"}]});
            if last_user.contains("paid-spend") {
                chunk["usage"] = json!({"input": 1000, "output": 1});
            }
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
    home_verdict(tag, hits, "NO", 0)
}

/// Like [`home_counting`], with the done-check answering `verdict` after `check_delay` ms.
fn home_verdict(tag: &str, hits: Arc<AtomicUsize>, verdict: &'static str, check_delay_ms: u64) -> PathBuf {
    let h = std::env::temp_dir().join(format!("tango-goal-e2e-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&h);
    std::fs::create_dir_all(&h).unwrap();
    let model = json!([{"id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
        "baseUrl": fake_model_verdict(hits, verdict, check_delay_ms), "apiKey": "k", "contextWindow": 128000, "retries": 0}]);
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

/// The done-check answers BLOCKED: everything left waits on an external condition and no
/// executable step can advance it. The goal is kept, the autopilot pauses, the pause is
/// announced once — and no further round is spent (this is the Keon 41/47 idle-spin).
#[test]
fn a_blocked_done_check_pauses_the_goal_once_and_spends_no_more_rounds() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = home_verdict("blocked", hits.clone(), "BLOCKED", 0);
    let mut s = start(&h, None);
    s.cmd(json!({"cmd": "goal", "text": "complete all tasks"}));
    let r = s.cmd(json!({"cmd": "prompt", "text": "go"}));
    assert_eq!(r["ok"], true, "{r}");
    let after = drain(&s, 1500);
    let pauses = after
        .iter()
        .filter(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("paused"))
        .count();
    assert_eq!(pauses, 1, "the pause is announced once: {after:?}");
    assert!(
        !after
            .iter()
            .any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("auto-continue")),
        "no continuation after the blocked verdict: {after:?}"
    );
    let g = s.goal();
    assert_eq!(g["goal"], "complete all tasks", "the goal is kept");
    assert_eq!(g["paused"], true, "and paused");
    // the turn and the done-check are all it spent; nothing follows in the quiet after
    let before = hits.load(Ordering::SeqCst);
    assert!(before >= 2, "turn + done-check: {before}");
    let later = drain(&s, 1200);
    assert_eq!(hits.load(Ordering::SeqCst), before, "no request follows the pause: {later:?}");
    // an explicit resume re-arms the goal — and the next blocked verdict pauses it again
    s.cmd(json!({"cmd": "goal", "op": "resume"}));
    let r = s.cmd(json!({"cmd": "prompt", "text": "go again"}));
    assert_eq!(r["ok"], true, "{r}");
    let after = drain(&s, 1500);
    assert!(
        after
            .iter()
            .any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("paused")),
        "resume carries on until the next blocked verdict: {after:?}"
    );
    assert_eq!(s.goal()["paused"], true);
    s.cmd(json!({"cmd": "goal", "op": "off"}));
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// The done-check answers STALLED: the last rounds only repeated the same read-only lookups
/// or rephrased one conclusion. Same fallback as BLOCKED — even with the round cap unlimited
/// (max 0), the autopilot cannot idle forever.
#[test]
fn a_stalled_done_check_pauses_the_goal_too() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = home_verdict("stalled", hits.clone(), "STALLED", 0);
    let mut s = start(&h, None);
    s.cmd(json!({"cmd": "goal", "text": "chase the last six"}));
    let cap = s.cmd(json!({"cmd": "goal", "text": "max 0"}));
    assert_eq!(cap["data"]["maxRounds"], 0, "{cap}"); // 0 = unlimited: the cap cannot save it
    s.cmd(json!({"cmd": "prompt", "text": "go"}));
    let after = drain(&s, 1500);
    assert!(
        after
            .iter()
            .any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("paused")),
        "the stalled pause arrives despite the unlimited cap: {after:?}"
    );
    assert!(
        !after
            .iter()
            .any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("auto-continue")),
        "no continuation round after the stalled verdict: {after:?}"
    );
    let g = s.goal();
    assert_eq!(g["goal"], "chase the last six");
    assert_eq!(g["paused"], true);
    s.cmd(json!({"cmd": "goal", "op": "off"}));
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// `/goal off` while the done-check is still asking: the check comes back NO, but the goal is
/// gone by then — no continuation is enqueued at all.
#[test]
fn goal_off_during_the_done_check_ends_the_autopilot() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = home_verdict("off-check", hits.clone(), "NO", 1200);
    let mut s = start(&h, None);
    s.cmd(json!({"cmd": "goal", "text": "ship the release"}));
    let r = s.cmd(json!({"cmd": "prompt", "text": "hello"}));
    assert_eq!(r["ok"], true, "{r}");
    // the turn is over; the done-check is in flight (1.2 s). Off lands inside that window.
    s.cmd(json!({"cmd": "goal", "op": "off"}));
    let after = drain(&s, 2500);
    assert!(
        !after
            .iter()
            .any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("auto-continue")),
        "the answered check finds no goal left: {after:?}"
    );
    assert!(s.goal()["goal"].is_null());
    let before = hits.load(Ordering::SeqCst);
    let later = drain(&s, 1000);
    assert_eq!(hits.load(Ordering::SeqCst), before, "turn + check only: {later:?}");
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// `/goal off` after a continuation was already queued: the slow turn below holds the worker,
/// so the continuation sits in the queue when off lands. It is retired at the head of the
/// queue — no model call — instead of waking the goal one last time.
#[test]
fn goal_off_retires_a_continuation_already_in_the_queue() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = home_verdict("off-queue", hits.clone(), "NO", 1500);
    let mut s = start(&h, None);
    s.cmd(json!({"cmd": "goal", "text": "ship the release"}));
    let r = s.cmd(json!({"cmd": "prompt", "text": "hello"}));
    assert_eq!(r["ok"], true, "{r}");
    // the done-check is in flight (1.5 s): queue a slow turn (3 s) behind it — it enters the
    // queue first, so the continuation the check enqueues sits behind it
    s.next += 1;
    let slow = s.next;
    writeln!(s.stdin, "{}", json!({"id": slow, "cmd": "prompt", "text": "slow blocker"})).unwrap();
    // the check answers NO: the continuation is announced and enqueued behind the slow turn
    let _ = s.wait(
        |v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("auto-continue"),
        "the continuation notice",
    );
    // the slow turn is now running: off lands while the continuation still waits its turn
    let g = s.cmd(json!({"cmd": "goal", "op": "off"}));
    assert!(g["data"]["goal"].is_null(), "{g}");
    s.wait(|v| v["type"] == "result" && v["id"] == json!(slow), "the slow turn's end");
    // the retired continuation spends no request and re-arms nothing
    let before = hits.load(Ordering::SeqCst);
    let after = drain(&s, 1500);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        before,
        "the queued continuation was retired, not run: {after:?}"
    );
    assert!(
        !after
            .iter()
            .any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("auto-continue")),
        "and nothing wakes the goal again: {after:?}"
    );
    assert!(s.goal()["goal"].is_null());
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// Write a goal file directly (the restored state a resumed session sees).
fn write_goal_file(h: &Path, sid: &str, v: Value) {
    let dir = h.join("goal");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{sid}.json")), format!("{v}\n")).unwrap();
}

fn restored_goal_value(text: &str, paused: bool, supervisor: Value) -> Value {
    json!({
        "text": text,
        "maxRounds": 20,
        "paused": paused,
        "rounds": 0,
        "supervisor": supervisor,
    })
}

/// Collect frames until a notice contains `needle`; panics with the seen frames on timeout.
fn wait_notice(s: &Serve, needle: &str, timeout_ms: u64) -> Vec<Value> {
    let mut out = Vec::new();
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_millis(timeout_ms) {
        if let Ok(v) = s.rx.recv_timeout(Duration::from_millis(100)) {
            let hit = v["type"] == "notice"
                && v["text"].as_str().unwrap_or("").contains(needle);
            out.push(v);
            if hit {
                return out;
            }
        }
    }
    panic!("timed out waiting for notice containing {needle:?}: {out:?}");
}

#[test]
fn a_failed_verdict_is_rechecked_without_blocking_itself() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = home_verdict("retry-check", hits.clone(), "YES", 0);
    let mut s = start(&h, None);
    let sid = s.session.clone();
    s.cmd(json!({"cmd":"prompt", "text":"prepare session"}));
    s.shutdown();
    write_goal_file(&h, &sid, restored_goal_value("verify result", false,
        json!({"active":[],"failed":["goal:check"],"deadline":1,"attempts":1})));
    let mut s = start(&h, Some(&sid));
    assert_eq!(s.goal()["supervisor"]["failed"], 1);
    s.cmd(json!({"cmd":"prompt", "text":"continue verification"}));
    wait_notice(&s, "Goal done", 5000);
    assert!(s.goal()["goal"].is_null());
    s.shutdown();
    let _ = std::fs::remove_dir_all(h);
}

/// A failed background job cannot be cleared by a model YES done-check. The first half is the
/// control (no failure: YES completes the goal); the second restores a persisted failed job and
/// proves YES never even gets a chance to approve it.
#[test]
fn a_supervised_failure_cannot_be_cleared_by_a_yes_done_check() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = home_verdict("supervised-yes", hits.clone(), "YES", 0);
    let mut s = start(&h, None);
    let sid = s.session.clone();
    // control: a clean goal completes on YES
    s.cmd(json!({"cmd": "goal", "text": "ship the guarded release"}));
    assert_eq!(s.cmd(json!({"cmd": "prompt", "text": "hello"}))["ok"], true);
    let after = drain(&s, 1500);
    assert!(
        after.iter().any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("Goal done")),
        "control: a clean YES completes the goal: {after:?}"
    );
    assert!(s.goal()["goal"].is_null());
    s.shutdown();

    let far = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 600_000;
    write_goal_file(
        &h,
        &sid,
        restored_goal_value(
            "ship the guarded release",
            false,
            json!({
                "active": ["process:424242:1"],
                "failed": [],
                "deadline": far,
                "attempts": 0,
                "fingerprints": {},
                "resources": [],
                "unknown": [],
                "interrupted": false,
                "awaiting_user": null,
                "blocked_reason": null,
                "needs_resume": false,
            }),
        ),
    );
    let mut s = start(&h, Some(&sid));
    let g = s.goal();
    assert_eq!(g["goal"], "ship the guarded release", "{g}");
    assert_eq!(g["state"], "recovering", "{g}");
    assert_eq!(g["supervisor"]["failed"], 1, "{g}");
    assert_eq!(g["supervisor"]["unknown"], 1, "restored active work is marked unknown: {g}");
    assert!(
        g["blockedReason"].as_str().unwrap_or("").contains("verification required"),
        "restart requires verification: {g}"
    );
    let before = hits.load(Ordering::SeqCst);
    assert_eq!(s.cmd(json!({"cmd": "prompt", "text": "continue please"}))["ok"], true);
    let after = drain(&s, 1800);
    assert_eq!(hits.load(Ordering::SeqCst) - before, 1, "only the user turn ran; no YES done-check: {after:?}");
    assert!(
        !after.iter().any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("Goal done")),
        "a failed job is never silently completed: {after:?}"
    );
    let g = s.goal();
    assert_eq!(g["goal"], "ship the guarded release", "the goal stays active: {g}");
    assert_eq!(g["supervisor"]["failed"], 1, "the failure stays tracked: {g}");
    let raw: Value = serde_json::from_str(
        &std::fs::read_to_string(h.join("goal").join(format!("{sid}.json"))).unwrap(),
    )
    .unwrap();
    assert!(raw["supervisor"]["failed"].as_array().unwrap().iter().any(|u| u == "process:424242:1"));
    assert!(!raw.to_string().contains("cargo test"), "no raw command is persisted");
    s.cmd(json!({"cmd": "goal", "op": "off"}));
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// Restored failed work does not recover before the first user prompt, then uses bounded retry
/// (persisted counter before dispatch), pauses with an explicit blocked reason when exhausted,
/// and never queues a duplicate recovery turn.
#[test]
fn restored_failed_work_is_bounded_and_does_not_duplicate_a_turn() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = home_verdict("supervised-bounded", hits.clone(), "NO", 0);
    let mut s = start(&h, None);
    assert_eq!(s.cmd(json!({"cmd": "prompt", "text": "seed"}))["ok"], true);
    let sid = s.session.clone();
    s.shutdown();
    write_goal_file(
        &h,
        &sid,
        restored_goal_value(
            "ship the bounded goal",
            false,
            json!({
                "active": [],
                "failed": ["process:777777:2"],
                "deadline": 1,
                "attempts": 2,
                "fingerprints": {},
                "resources": [],
                "unknown": [],
                "interrupted": false,
                "awaiting_user": null,
                "blocked_reason": null,
                "needs_resume": false,
            }),
        ),
    );
    let mut s = start(&h, Some(&sid));
    // no automatic turn before the first user prompt of this serve
    let before = hits.load(Ordering::SeqCst);
    let early = drain(&s, 2500);
    assert_eq!(hits.load(Ordering::SeqCst), before, "no wake before first prompt: {early:?}");
    assert!(!early.iter().any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("goal recovery")));
    assert_eq!(s.goal()["supervisor"]["attempts"], 2, "attempt counter unchanged before prompt");
    // first user prompt arms the tick
    assert_eq!(s.cmd(json!({"cmd": "prompt", "text": "go ahead"}))["ok"], true);
    let recovery = wait_notice(&s, "goal recovery (attempt 3/3)", 8000);
    assert_eq!(
        recovery.iter().filter(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("goal recovery")).count(),
        1,
        "exactly one recovery turn: {recovery:?}"
    );
    let paused = wait_notice(&s, "Goal paused: background recovery failed 3 times", 8000);
    assert!(
        !paused.iter().any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("auto-continue")),
        "no duplicate continuation: {paused:?}"
    );
    let g = s.goal();
    assert_eq!(g["paused"], true, "{g}");
    assert_eq!(g["state"], "paused", "{g}");
    assert_eq!(g["supervisor"]["attempts"], 3, "{g}");
    assert!(
        g["blockedReason"].as_str().unwrap_or("").contains("3 attempts"),
        "explicit blocked reason: {g}"
    );
    let before = hits.load(Ordering::SeqCst);
    let quiet = drain(&s, 2500);
    assert_eq!(hits.load(Ordering::SeqCst), before, "exhausted recovery spends no more turns: {quiet:?}");
    assert!(!quiet.iter().any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("goal recovery")));
    s.cmd(json!({"cmd": "goal", "op": "off"}));
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn free_model_goal_recovery_ignores_historical_metered_spend() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = std::env::temp_dir().join(format!("tango-goal-free-budget-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&h);
    std::fs::create_dir_all(&h).unwrap();
    let url = fake_model_verdict(hits.clone(), "NO", 0);
    let models = json!([
        {"id":"mock/mock","provider":"mock","model":"mock","api":"openai-completions","baseUrl":url,"apiKey":"k","contextWindow":128000,"retries":0,"cost":{"input":1000000.0,"output":0.0}},
        {"id":"mock/free","provider":"mock","model":"free","api":"openai-completions","baseUrl":url,"apiKey":"k","contextWindow":128000,"retries":0,"billing":"free"}
    ]);
    std::fs::write(h.join("models.json"), models.to_string()).unwrap();
    std::fs::write(
        h.join("config.json"),
        json!({"model":"mock/mock","predictNext":false,"warming":false,"snapshotAsk":false,"language":"en","mcpServers":{},"hooks":{}}).to_string(),
    )
    .unwrap();
    let mut s = start(&h, None);
    assert_eq!(s.cmd(json!({"cmd":"prompt","text":"paid-spend"}))["ok"], true);
    assert_eq!(s.cmd(json!({"cmd":"set_model","modelId":"mock/free"}))["ok"], true);
    s.cmd(json!({"cmd":"goal","text":"finish the free turn"}));
    assert_eq!(s.cmd(json!({"cmd":"prompt","text":"free-run"}))["ok"], true);
    let continued = drain(&s, 2000);
    assert!(
        continued.iter().any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("auto-continue")),
        "free recovery must not be blocked by historical spend: {continued:?}"
    );
    assert_ne!(s.goal()["state"], "waiting", "no budget wait on a free model");
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// Pause, off and interrupt all block automatic supervision; off clears persisted failure state.
#[test]
fn pause_off_and_interrupt_prevent_automatic_recovery() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = home_verdict("supervised-boundaries", hits.clone(), "NO", 0);
    let mut s = start(&h, None);
    assert_eq!(s.cmd(json!({"cmd": "prompt", "text": "seed"}))["ok"], true);
    let sid = s.session.clone();
    s.shutdown();
    let sup = json!({
        "active": [],
        "failed": ["process:888888:3"],
        "deadline": 1,
        "attempts": 0,
        "fingerprints": {},
        "resources": [],
        "unknown": [],
        "interrupted": false,
        "awaiting_user": null,
        "blocked_reason": null,
        "needs_resume": false,
    });
    // paused: no recovery even though due
    write_goal_file(&h, &sid, restored_goal_value("paused goal", true, sup.clone()));
    let mut s = start(&h, Some(&sid));
    assert_eq!(s.cmd(json!({"cmd": "prompt", "text": "hello"}))["ok"], true);
    let before = hits.load(Ordering::SeqCst);
    let after = drain(&s, 2500);
    assert_eq!(hits.load(Ordering::SeqCst), before, "paused goal schedules nothing: {after:?}");
    assert!(!after.iter().any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("goal recovery")));
    assert_eq!(s.goal()["paused"], true);
    // off clears the goal and its supervised failure state
    s.cmd(json!({"cmd": "goal", "op": "off"}));
    assert!(s.goal()["goal"].is_null());
    let before = hits.load(Ordering::SeqCst);
    let after = drain(&s, 2200);
    assert_eq!(hits.load(Ordering::SeqCst), before, "off never recovers: {after:?}");
    let raw: Value = serde_json::from_str(
        &std::fs::read_to_string(h.join("goal").join(format!("{sid}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(raw["supervisor"]["failed"].as_array().map(|a| a.len()), Some(0), "{raw}");
    s.shutdown();

    // interrupt: a stop mid-turn keeps the goal but suppresses recovery
    write_goal_file(&h, &sid, restored_goal_value("interrupted goal", false, sup));
    let mut s = start(&h, Some(&sid));
    s.next += 1;
    let turn = s.next;
    writeln!(s.stdin, "{}", json!({"id": turn, "cmd": "prompt", "text": "slow hello"})).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    writeln!(s.stdin, "{}", json!({"cmd": "interrupt"})).unwrap();
    s.wait(|v| v["type"] == "result" && v["id"] == json!(turn), "interrupted prompt result");
    let before = hits.load(Ordering::SeqCst);
    let after = drain(&s, 2500);
    assert_eq!(hits.load(Ordering::SeqCst), before, "interrupt stops automatic recovery: {after:?}");
    assert!(!after.iter().any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("goal recovery")));
    let g = s.goal();
    assert_eq!(g["goal"], "interrupted goal", "the goal survives an interrupt: {g}");
    assert_eq!(g["state"], "interrupted", "{g}");
    s.cmd(json!({"cmd": "goal", "op": "off"}));
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// A real background job launched by the mock SSE tool (`exit 3`) is registered as supervised
/// work, triggers one bounded recovery wake, and its failure can never be approved by the
/// done-check.
#[test]
fn a_real_failed_background_job_wakes_the_goal_once_without_completing_it() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = home_verdict("supervised-real-fail", hits.clone(), "NO", 0);
    let mut s = start(&h, None);
    s.cmd(json!({"cmd": "goal", "text": "run the failing job and recover"}));
    assert_eq!(s.cmd(json!({"cmd": "prompt", "text": "please launch-failing-job"}))["ok"], true);
    let frames = wait_notice(&s, "goal recovery (attempt 1/3)", 10_000);
    let g = s.goal();
    assert_eq!(g["goal"], "run the failing job and recover", "the goal is not completed: {g}");
    assert!(
        g["supervisor"]["failed"].as_u64().unwrap_or(0) >= 1,
        "the failed background job is tracked: {g}"
    );
    assert!(!frames.is_empty(), "the recovery cue reached the client");
    // let the one recovery turn actually run, then verify no duplicate follows in the window
    std::thread::sleep(Duration::from_millis(1000));
    let before = hits.load(Ordering::SeqCst);
    assert_eq!(before, 3, "tool-call turn (2 requests) + one recovery turn, no done-check");
    let quiet = drain(&s, 2600);
    assert_eq!(hits.load(Ordering::SeqCst), before, "no duplicate recovery turn inside the retry window: {quiet:?}");
    assert!(!quiet.iter().any(|v| v["type"] == "notice" && v["text"].as_str().unwrap_or("").contains("goal recovery")));
    assert_eq!(s.goal()["goal"], "run the failing job and recover");
    s.cmd(json!({"cmd": "goal", "op": "off"}));
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}
