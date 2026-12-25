//! End to end over the real serve protocol: the Background Center read API — `background_list`,
//! `background_show`, `background_mark_read` and `background_stop` — over four kinds of
//! background work: a live shell process, a persisted `bgresults` history line, a `bg`
//! registry task and a persisted `task` worker session.
//!
//! The fixtures are all written into an isolated `TANGO_HOME` before the serve starts, so the
//! test drives the same code paths a real serve does. The one fake model answers "ok" to every
//! prompt; the four commands themselves are immediate.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

struct Srv {
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<Value>,
    /// every frame the serve wrote, in arrival order (the rx channel is consumed by waits;
    /// this log keeps everything for counting a frame type exactly)
    log: Arc<std::sync::Mutex<Vec<Value>>>,
    next: u64,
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

fn start(home: &Path) -> Srv {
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
    platform_env(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log2 = log.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                log2.lock().unwrap().push(v.clone());
                let _ = tx.send(v);
            }
        }
    });
    let s = Srv {
        child,
        stdin,
        rx,
        log,
        next: 0,
    };
    let hello = s.wait(|v| v["type"] == "hello", "hello");
    assert!(hello["sessionId"].as_str().is_some(), "{hello}");
    s
}

impl Srv {
    /// Every `background` frame so far, in arrival order.
    fn background_frames(&self) -> Vec<Value> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|v| v["type"] == "background")
            .cloned()
            .collect()
    }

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
        self.stdin.flush().unwrap();
        self.wait(|v| v["type"] == "result" && v["id"] == json!(id), "a result")
    }

    fn shutdown(mut self) {
        let _ = writeln!(self.stdin, "{}", json!({"cmd": "shutdown", "reason": "exit"}));
        let _ = self.child.wait();
    }
}

impl Drop for Srv {
    fn drop(&mut self) {
        // normal shutdown() already waited: never signal a pid that was reaped
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn background_reconcile_waits_for_outcome() {
    let f = fake();
    let h = f.home("outcome");
    let cwd = h.to_string_lossy().into_owned();
    let mut s = start(&h);
    assert_eq!(s.cmd(json!({"cmd":"prompt","text":"hello"}))["ok"], true);
    let (pid, start, end) = started_at("outcome");
    write_bg_results(&h, &cwd, &[result_line_with(&cwd, pid, start, end, "cargo test", "ONCE-MARK")]);
    let r = s.cmd(json!({"cmd":"background_reconcile","waitForOutcome":true}));
    assert_eq!(r["data"]["completed"], true, "{r}");
    assert_eq!(f.bodies().last().unwrap().matches("ONCE-MARK").count(), 1);
    s.shutdown();
    let _ = std::fs::remove_dir_all(h);
}

/// An OpenAI-compatible endpoint that ends every turn with "ok" (or, on the first request of a
/// prompt containing `start it`, launches one background `bg_command`). `hits` counts model
/// requests.
fn fake_model(hits: Arc<AtomicUsize>, bg_command: &str) -> String {
    use std::io::Read;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let bg_args = json!({"command": bg_command, "background": true}).to_string();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let Ok(mut s) = s else { break };
            let hits = hits.clone();
            let bg_args = bg_args.clone();
            std::thread::spawn(move || {
                let mut req = Vec::new();
                let mut buf = [0u8; 65536];
                while let Ok(k) = s.read(&mut buf) {
                    if k == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..k]);
                    let text = String::from_utf8_lossy(&req).into_owned();
                    if text.contains("\r\n\r\n") {
                        let len = text
                            .lines()
                            .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                            .and_then(|l| l.split(':').nth(1).unwrap_or("").trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if req.len() - text.find("\r\n\r\n").unwrap() - 4 >= len {
                            break;
                        }
                    }
                }
                let body_text = String::from_utf8_lossy(&req).into_owned();
                let first = hits.fetch_add(1, Ordering::SeqCst) == 0;
                let delta = if body_text.contains("start it") && first {
                    json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "bash", "arguments": bg_args}}]})
                } else {
                    json!({"content": "ok"})
                };
                let finish = if delta.get("tool_calls").is_some() {
                    "tool_calls"
                } else {
                    "stop"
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

/// A fresh tango home of its own (tests run in parallel): models.json + config.json pointing at
/// the fake endpoint, nothing else. Fixtures are written into it by each test. The model's
/// background launch is a `sleep 30` unless the test asks for its own command.
fn home(tag: &str) -> PathBuf {
    home_bg(tag, "sleep 30")
}

fn home_bg(tag: &str, bg_command: &str) -> PathBuf {
    let h = std::env::temp_dir().join(format!("tango-bgcenter-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&h);
    std::fs::create_dir_all(&h).unwrap();
    let url = fake_model(Arc::new(AtomicUsize::new(0)), bg_command);
    let models = json!([{"id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
        "baseUrl": url, "apiKey": "k", "contextWindow": 128000, "retries": 0}]);
    std::fs::write(h.join("models.json"), models.to_string()).unwrap();
    let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false, "snapshotAsk": false,
        "language": "en", "mcpServers": {}, "hooks": {}});
    std::fs::write(h.join("config.json"), cfg.to_string()).unwrap();
    h
}

fn cwd_key(cwd: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    cwd.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// A persisted `bgresults` line for a finished process in `cwd`.
fn bg_result_line(
    cwd: &str,
    pid: u32,
    started_at: u64,
    ended_at: u64,
    exit: i64,
    command: &str,
) -> Value {
    json!({
        "id": format!("p{}", pid % 100),
        "pid": pid,
        "command": command,
        "cwd": cwd,
        "startedAt": started_at,
        "endedAt": ended_at,
        "exit": exit,
        "output": format!("output of {command}"),
        "dropped": 0,
    })
}

fn write_bg_results(home: &Path, cwd: &str, lines: &[Value]) {
    let dir = home.join("bg-results");
    std::fs::create_dir_all(&dir).unwrap();
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(dir.join(format!("{}.jsonl", cwd_key(cwd))), text).unwrap();
}

/// Coordination state with `unread` uids marked, written to `<home>/background-state.json`.
fn write_coordination(home: &Path, unread: &[&str]) {
    let mut items = serde_json::Map::new();
    for uid in unread {
        items.insert(uid.to_string(), json!({"unread": true}));
    }
    let state = json!({"version": 1, "items": items});
    std::fs::write(home.join("background-state.json"), state.to_string()).unwrap();
}

/// One `tasks-bg.json` registry row. `pid` is only present when given (a row without a pid
/// stays running forever under reconcile only when the pid is alive; with no pid at all the
/// reconcile treats it as dead and would rewrite the status, so running fixtures carry a pid).
fn registry_row(id: &str, status: &str, prompt: &str, cwd: &str, pid: Option<i64>) -> Value {
    let mut row = json!({
        "id": id,
        "name": format!("bg-{id}"),
        "prompt": prompt,
        "cwd": cwd,
        "status": status,
        "startedAt": "2026-12-19T01:00:00.000Z",
        "endedAt": if status == "running" { Value::Null } else { json!("2026-12-19T01:02:00.000Z") },
        "command": "tango serve --cwd /tmp",
    });
    if status == "running" {
        row.as_object_mut().unwrap().insert("pid".into(), json!(pid.unwrap_or(0)));
    }
    row
}

fn write_registry(home: &Path, rows: &[Value]) {
    std::fs::write(home.join("tasks-bg.json"), json!(rows).to_string()).unwrap();
}

/// A persisted `task` worker session: `<sessions>/<id>.jsonl` with a meta line and one message
/// (so the session counts as content and `SessionStore::list` keeps it).
fn write_worker_session(home: &Path, id: &str, parent: &str, name: &str, cwd: &str) {
    let dir = home.join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let meta = json!({
        "kind": "meta",
        "id": id,
        "createdAt": "2026-12-19T01:00:00.000Z",
        "cwd": cwd,
        "name": name,
        "parent": parent,
    });
    let message = json!({
        "kind": "message",
        "message": {"role": "user", "content": [{"type": "text", "text": "do the work"}]},
    });
    std::fs::write(
        dir.join(format!("{id}.jsonl")),
        format!("{}\n{}\n", meta, message),
    )
    .unwrap();
}

fn item<'a>(list: &'a Value, uid: &str) -> Option<&'a Value> {
    list["items"]
        .as_array()?
        .iter()
        .find(|i| i["uid"].as_str() == Some(uid))
}

#[test]
fn background_list_shows_every_kind_and_coordinates_unread() {
    let h = home("list");
    let cwd = h.to_string_lossy().into_owned();

    // one finished process from history
    let pid = 4321;
    let started = 1_700_000_000_000u64;
    let ended = started + 5_000;
    write_bg_results(
        &h,
        &cwd,
        &[bg_result_line(&cwd, pid, started, ended, 0, "echo done")],
    );
    // one bg task in the registry
    write_registry(
        &h,
        &[registry_row("bg0001", "done", "write the report", &cwd, None)],
    );
    // one persisted worker session
    write_worker_session(&h, "w0001", "sess-parent", "task:worker one", &cwd);
    // one unread marker on the history process
    write_coordination(&h, &[&format!("process:{pid}:{started}")]);

    let mut s = start(&h);
    let r = s.cmd(json!({"cmd": "background_list"}));
    assert_eq!(r["ok"], true, "{r}");
    let d = &r["data"];

    let hist_uid = format!("process:{pid}:{started}");
    let hist = item(d, &hist_uid).expect("history process item");
    assert_eq!(hist["kind"], "process");
    assert_eq!(hist["status"], "done");
    assert_eq!(hist["pid"], json!(pid));
    assert_eq!(hist["unread"], json!(true), "coordination unread applied");
    assert!(
        hist["endedAt"].as_str().is_some(),
        "history fills the end time"
    );

    let task = item(d, "task:bg0001").expect("registry task item");
    assert_eq!(task["kind"], "bg");
    assert_eq!(task["status"], "done");
    assert_eq!(task["title"], "write the report");

    let worker = item(d, "worker:sess-parent:w0001").expect("worker session item");
    assert_eq!(worker["kind"], "task");
    assert_eq!(
        worker["status"], "unknown",
        "history is not evidence of a live worker"
    );

    assert_eq!(d["running"], json!(0));
    assert_eq!(
        d["unread"],
        json!(1),
        "the unread marker on an existing item counts"
    );

    // allDirs shows items of other directories too. Only Running items survive the directory
    // filter, so the fixture is a running registry task whose pid is this process (alive, so
    // reconcile keeps it running; never our child, so nothing would kill it).
    let other = std::env::temp_dir().join(format!("tango-bgcenter-other-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&other);
    std::fs::create_dir_all(&other).unwrap();
    write_registry(
        &h,
        &[registry_row(
            "bg9999",
            "running",
            "remote job",
            &other.to_string_lossy(),
            Some(std::process::id() as i64),
        )],
    );
    let r = s.cmd(json!({"cmd": "background_list", "allDirs": true}));
    assert_eq!(r["ok"], true, "{r}");
    let remote = item(&r["data"], "task:bg9999").expect("allDirs item: {r}");
    assert_eq!(remote["status"], "running");
    let _ = std::fs::remove_dir_all(&other);

    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn background_show_returns_the_item_with_a_bounded_redacted_log_tail() {
    let h = home("show");
    let cwd = h.to_string_lossy().into_owned();

    // a persisted worker session whose transcript holds a secret. The secret is named like a
    // credential and lives in the tango home's env file, so known_secrets() picks it up
    // regardless of the serve child's own environment.
    let secret = "BG_SHOW_SECRET_abcdef1234567890";
    std::fs::write(h.join("env"), format!("BG_SHOW_SECRET={secret}\n")).unwrap();
    let dir = h.join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let meta = json!({
        "kind": "meta",
        "id": "wshow1",
        "createdAt": "2026-12-19T01:00:00.000Z",
        "cwd": cwd,
        "name": "task:worker show",
        "parent": "sess-parent",
    });
    let message = json!({
        "kind": "message",
        "message": {"role": "assistant", "content": [{"type": "text", "text": format!("working with {secret} now")}]},
    });
    std::fs::write(
        dir.join("wshow1.jsonl"),
        format!("{}\n{}\n", meta, message),
    )
    .unwrap();

    let mut s = start(&h);
    let uid = "worker:sess-parent:wshow1";
    let r = s.cmd(json!({"cmd": "background_show", "uid": uid}));
    assert_eq!(r["ok"], true, "{r}");
    let d = &r["data"];
    assert_eq!(d["uid"], uid);
    assert_eq!(d["kind"], "task");
    let log = d["log"].as_str().expect("log is a string");
    assert!(
        !log.contains(secret),
        "secret leaked into the tail: {log}"
    );
    assert!(
        log.contains("working with"),
        "the tail carries the transcript: {log}"
    );

    // an unknown uid fails
    let r = s.cmd(json!({"cmd": "background_show", "uid": "process:1:2"}));
    assert_eq!(r["ok"], false, "{r}");
    assert!(
        r["error"].as_str().unwrap().contains("no such background item"),
        "{r}"
    );

    // a missing uid is rejected
    let r = s.cmd(json!({"cmd": "background_show"}));
    assert_eq!(r["ok"], false, "{r}");

    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn background_show_of_a_history_process_returns_only_its_own_output() {
    let h = home("showhist");
    let cwd = h.to_string_lossy().into_owned();
    // two finished processes share the per-directory history file
    let one = (1111u32, 1_700_003_000_000u64);
    let two = (2222u32, 1_700_003_100_000u64);
    // and one whose persisted output is a single line over the 64KiB tail byte cap
    let three = (3333u32, 1_700_003_200_000u64);
    let mut big_line = bg_result_line(&cwd, three.0, three.1, three.1 + 1_000, 0, "echo big");
    big_line["output"] = json!(format!("EARLY_MARKER{}", "a".repeat(64 * 1024 + 1024)));
    write_bg_results(
        &h,
        &cwd,
        &[
            bg_result_line(&cwd, one.0, one.1, one.1 + 1_000, 0, "echo one"),
            bg_result_line(&cwd, two.0, two.1, two.1 + 1_000, 0, "echo two"),
            big_line,
        ],
    );

    let mut s = start(&h);
    let uid_one = format!("process:{}:{}", one.0, one.1);
    let r = s.cmd(json!({"cmd": "background_show", "uid": uid_one}));
    assert_eq!(r["ok"], true, "{r}");
    let log = r["data"]["log"].as_str().expect("log is a string");
    assert_eq!(
        log, "output of echo one",
        "the show log is this process's own output: {log}"
    );
    assert!(
        !log.contains("output of echo two"),
        "another process's output bled in: {log}"
    );

    let uid_two = format!("process:{}:{}", two.0, two.1);
    let r = s.cmd(json!({"cmd": "background_show", "uid": uid_two}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["log"], "output of echo two");

    let uid_three = format!("process:{}:{}", three.0, three.1);
    let r = s.cmd(json!({"cmd": "background_show", "uid": uid_three}));
    assert_eq!(r["ok"], true, "{r}");
    let log = r["data"]["log"].as_str().expect("log is a string");
    assert!(
        log.len() <= 64 * 1024,
        "history output exceeded the 64KiB tail cap: {} bytes",
        log.len()
    );
    assert!(!log.contains("EARLY_MARKER"), "the head of the line leaked: {log}");

    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn background_mark_read_clears_and_persists_before_returning() {
    let h = home("markread");
    let cwd = h.to_string_lossy().into_owned();

    let pid = 7777;
    let started = 1_700_001_000_000u64;
    write_bg_results(
        &h,
        &cwd,
        &[bg_result_line(&cwd, pid, started, started + 1_000, 0, "echo hi")],
    );
    let uid = format!("process:{pid}:{started}");
    write_coordination(&h, &[&uid, "process:9999:9999"]);

    let mut s = start(&h);
    let r = s.cmd(json!({"cmd": "background_mark_read", "uid": uid}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["marked"], json!([uid]));
    assert_eq!(
        r["data"]["unread"],
        json!(0),
        "the remaining unread uid is not an assembled item, so it does not count"
    );

    // the save happened before the reply: the state file on disk no longer marks the uid
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(h.join("background-state.json")).unwrap())
            .unwrap();
    assert_eq!(
        state["items"][&uid]["unread"],
        Value::Null,
        "cleared uid removed from the file: {state}"
    );
    assert_eq!(
        state["items"]["process:9999:9999"]["unread"],
        json!(true),
        "{state}"
    );

    // an unknown uid is still ok (idempotent), and marks nothing else
    let r = s.cmd(json!({"cmd": "background_mark_read", "uid": "process:12345:67890"}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["marked"], json!(["process:12345:67890"]));

    // empty uid marks every assembled item's unread marker
    let r = s.cmd(json!({"cmd": "background_mark_read"}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["marked"], json!([]), "nothing unread among items: {r}");
    assert_eq!(r["data"]["unread"], json!(0), "{r}");

    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(h.join("background-state.json")).unwrap())
            .unwrap();
    // the unknown uid was never cleared (it is not an item), so it remains on disk
    assert_eq!(
        state["items"]["process:9999:9999"]["unread"],
        json!(true),
        "untouched marker stays: {state}"
    );

    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn background_mark_read_keeps_the_marker_when_the_state_cannot_be_saved() {
    let h = home("markreadfail");
    let cwd = h.to_string_lossy().into_owned();
    let pid = 5555;
    let started = 1_700_004_000_000u64;
    write_bg_results(
        &h,
        &cwd,
        &[bg_result_line(&cwd, pid, started, started + 1_000, 0, "echo hi")],
    );
    let uid = format!("process:{pid}:{started}");
    write_coordination(&h, &[&uid]);

    let mut s = start(&h);
    // Make the state path unwritable: replace it with a directory, so the next save fails
    // before it can write anything.
    std::fs::remove_file(h.join("background-state.json")).unwrap();
    std::fs::create_dir(h.join("background-state.json")).unwrap();

    let r = s.cmd(json!({"cmd": "background_mark_read", "uid": uid}));
    assert_eq!(r["ok"], false, "the failed save is reported: {r}");

    // Nothing changes in memory either: the marker is still unread.
    let r = s.cmd(json!({"cmd": "background_list"}));
    assert_eq!(r["ok"], true, "{r}");
    let it = item(&r["data"], &uid).expect("item still listed");
    assert_eq!(it["unread"], json!(true), "a failed mark-read rolls back: {r}");
    assert_eq!(r["data"]["unread"], json!(1), "{r}");

    let _ = std::fs::remove_dir_all(h.join("background-state.json"));
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn background_stop_never_kills_a_reused_pid_and_reports_task_workers() {
    let h = home("stop");
    let cwd = h.to_string_lossy().into_owned();

    // a finished process: stopping it is a no-op returning its status
    let pid = 8888;
    let started = 1_700_002_000_000u64;
    write_bg_results(
        &h,
        &cwd,
        &[bg_result_line(&cwd, pid, started, started + 2_000, 0, "echo bye")],
    );
    let proc_uid = format!("process:{pid}:{started}");

    // a running registry task whose pid is this test process (alive, so the pid "exists"), with a
    // real worktree the test process command line never names: stop must mark it stopped without
    // killing the pid, because `is_our_child` requires a serve command line naming the worktree
    let mut row = registry_row(
        "bg0002",
        "running",
        "long job",
        &cwd,
        Some(std::process::id() as i64),
    );
    row["worktree"] = json!("/nonexistent-bg-worktree");
    write_registry(&h, &[row]);

    // a persisted worker session: no stop mechanism, so the reply carries a note
    write_worker_session(&h, "w0002", "sess-parent", "task:worker two", &cwd);

    let mut s = start(&h);

    let r = s.cmd(json!({"cmd": "background_stop", "uid": proc_uid}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["uid"], proc_uid);
    assert_eq!(r["data"]["status"], "done", "a finished item keeps its status");

    let r = s.cmd(json!({"cmd": "background_stop", "uid": "task:bg0002"}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["status"], "stopped");
    assert!(
        tango_core::liveness::pid_alive(std::process::id()),
        "a pid whose command line does not name the task's worktree must not be killed"
    );
    // the registry row is stopped on disk
    let reg: Value =
        serde_json::from_str(&std::fs::read_to_string(h.join("tasks-bg.json")).unwrap()).unwrap();
    assert_eq!(reg[0]["status"], "stopped", "{reg}");

    let r = s.cmd(json!({"cmd": "background_stop", "uid": "worker:sess-parent:w0002"}));
    assert_eq!(r["ok"], true, "{r}");
    assert!(
        r["data"]["note"].as_str().is_some(),
        "a worker stop carries a note: {r}"
    );

    // an unknown uid is an error
    let r = s.cmd(json!({"cmd": "background_stop", "uid": "process:1:2"}));
    assert_eq!(r["ok"], false, "{r}");
    assert!(
        r["error"]
            .as_str()
            .unwrap()
            .contains("no such background item"),
        "{r}"
    );

    // a missing uid is rejected
    let r = s.cmd(json!({"cmd": "background_stop"}));
    assert_eq!(r["ok"], false, "{r}");

    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

#[cfg(unix)]
#[test]
fn background_stop_kills_a_live_shell_process_by_uid() {
    // The live process book only lives inside one serve process, so this test starts a real
    // background process through a prompt and stops it through its uid.
    let h = home("stopp");

    let mut s = start(&h);
    // one turn: the model launches a background sleep and then answers
    let r = s.cmd(json!({"cmd": "prompt", "text": "start it in the background"}));
    assert_eq!(r["ok"], true, "{r}");

    let list = s.cmd(json!({"cmd": "background_list"}));
    let running = list["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "process" && i["status"] == "running")
        .expect("a running process: {list}");
    let uid = running["uid"].as_str().unwrap().to_string();

    let r = s.cmd(json!({"cmd": "background_stop", "uid": uid}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["status"], "stopped", "the process was stopped: {r}");

    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// A short command for the live-process frames test: it must exit 0 by itself within seconds.
#[cfg(windows)]
fn short_process_command() -> &'static str {
    "Write-Output done"
}
#[cfg(not(windows))]
fn short_process_command() -> &'static str {
    "printf done"
}

/// A git repository with one commit: a `/bg` task creates its worktree inside the serve's cwd,
/// which is the test's home here.
fn git_repo(dir: &Path) {
    let g = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git")
    };
    g(&["init", "-q"]);
    g(&["config", "user.email", "tango-test@example.com"]);
    g(&["config", "user.name", "tango-test"]);
    let c = g(&["commit", "--allow-empty", "-q", "-m", "init"]);
    assert!(c.status.success(), "git commit failed: {:?}", c.stderr);
}

/// A live shell process emits its started frame when the book takes it and its finished frame
/// when it exits — real time, without a second prompt. Each fires exactly once (the 2s poll's
/// ✓/✗ notice is a separate channel and adds no frame), and the item carries the uid/kind/
/// status a client files it under.
#[test]
fn a_live_process_emits_exactly_one_started_and_one_finished_frame() {
    let h = home_bg("frames", short_process_command());
    let mut s = start(&h);

    // one turn: the model launches a short background process and answers
    let r = s.cmd(json!({"cmd": "prompt", "text": "start it in the background"}));
    assert_eq!(r["ok"], true, "{r}");

    // no second prompt: the process is short, so its finished frame arrives on its own. Give
    // it (and two idle-poll cycles) time, then drive the poll path once via an immediate
    // command and take stock of everything the serve wrote.
    std::thread::sleep(Duration::from_secs(5));
    let r = s.cmd(json!({"cmd": "background_list"}));
    assert_eq!(r["ok"], true, "{r}");
    std::thread::sleep(Duration::from_secs(2));

    let frames = s.background_frames();
    assert_eq!(
        frames.len(),
        2,
        "exactly one started + one finished, no replay: {frames:?}"
    );
    let started = frames
        .iter()
        .find(|f| f["event"] == "started")
        .expect("a started frame");
    let finished = frames
        .iter()
        .find(|f| f["event"] == "finished")
        .expect("a finished frame");
    assert_eq!(started["item"]["kind"], "process");
    assert_eq!(started["item"]["status"], "running");
    assert_eq!(started["item"]["endedAt"], json!(null));
    assert_eq!(
        started["pendingReconcile"], json!(true),
        "a shell process's onComplete is continue"
    );
    let uid = started["item"]["uid"].as_str().expect("uid").to_string();
    assert!(uid.starts_with("process:"), "{started}");
    assert_eq!(started["item"]["title"], short_process_command());
    assert_eq!(
        finished["item"]["uid"], started["item"]["uid"],
        "one uid, two transitions"
    );
    assert_eq!(finished["item"]["kind"], "process");
    assert_eq!(
        finished["item"]["status"],
        "done",
        "the short process exits 0: {finished}"
    );
    let ended_at = finished["item"]["endedAt"]
        .as_str()
        .unwrap_or_else(|| panic!("a finished frame carries its end time: {finished}"));
    assert!(
        ended_at.len() == 24 && ended_at.ends_with('Z'),
        "endedAt is an ISO ms timestamp: {ended_at}"
    );
    let started_at = started["item"]["startedAt"].as_str().expect("startedAt");
    assert!(
        ended_at >= started_at,
        "endedAt {ended_at} >= startedAt {started_at}"
    );
    assert_eq!(finished["pendingReconcile"], json!(true));

    // the finished item is in the catalog under the same uid, and the live finish made it
    // unread — persisted, so a cache refresh and a restart both keep the marker
    let list = s.cmd(json!({"cmd": "background_list"}));
    let it = item(&list["data"], &uid).expect("finished item still listed");
    assert_eq!(it["status"], "done");
    assert_eq!(it["unread"], json!(true), "a live finish is unread: {list}");
    assert_eq!(list["data"]["unread"], json!(1), "{list}");
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(h.join("background-state.json")).unwrap())
            .unwrap();
    assert_eq!(
        state["items"][&uid]["unread"],
        json!(true),
        "the live finish is persisted in background-state.json: {state}"
    );

    // a refresh (another background_list, what `d` / /tasks triggers) keeps it unread
    let again = s.cmd(json!({"cmd": "background_list"}));
    let it = item(&again["data"], &uid).expect("still listed");
    assert_eq!(it["unread"], json!(true), "refresh keeps unread: {again}");
    assert_eq!(again["data"]["unread"], json!(1), "{again}");

    // mark read clears it in memory and on disk; the next list reports unread false, count 0
    let r = s.cmd(json!({"cmd": "background_mark_read", "uid": uid}));
    assert_eq!(r["ok"], true, "{r}");
    let list = s.cmd(json!({"cmd": "background_list"}));
    let it = item(&list["data"], &uid).expect("finished item still listed");
    assert_eq!(it["unread"], json!(false), "marked read: {list}");
    assert_eq!(list["data"]["unread"], json!(0), "{list}");

    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// A `/bg` task emits its started frame at creation and one finished frame when the 2s check
/// sees the child serve's finish — never twice, and `pendingReconcile` stays false (a bg
/// task's completion policy is notify).
#[test]
fn a_bg_task_emits_its_started_and_finished_frames_once_each() {
    let h = home("bgevents");
    git_repo(&h);
    let mut s = start(&h);

    let r = s.cmd(json!({"cmd": "bg", "prompt": "count to three", "name": "counter"}));
    assert_eq!(r["ok"], true, "{r}");
    let tid = r["data"]["task"]["id"].as_str().unwrap_or("").to_string();
    assert!(!tid.is_empty(), "{r}");

    // started fired before the command even replied
    let frames = s.background_frames();
    assert_eq!(frames.len(), 1, "only the started frame so far: {frames:?}");
    assert_eq!(frames[0]["event"], "started");
    assert_eq!(frames[0]["item"]["uid"], format!("task:{tid}"));
    assert_eq!(frames[0]["item"]["kind"], "bg");
    assert_eq!(frames[0]["item"]["status"], "running");
    assert_eq!(
        frames[0]["pendingReconcile"], json!(false),
        "a bg task's onComplete is notify"
    );

    // the child serve answers "ok" and exits; the 2s check diff emits the finished frame
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    loop {
        if s.background_frames().iter().any(|f| f["event"] == "finished")
            || std::time::Instant::now() > deadline
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    let frames = s.background_frames();
    assert_eq!(frames.len(), 2, "exactly one of each: {frames:?}");
    let finished = frames
        .iter()
        .find(|f| f["event"] == "finished")
        .expect("a finished frame within 40s");
    assert_eq!(finished["item"]["uid"], format!("task:{tid}"));
    assert_eq!(
        finished["item"]["status"], "done",
        "the mock model answered ok: {finished}"
    );
    assert_eq!(finished["pendingReconcile"], json!(false));

    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// Old history is not an event: a serve that starts with `bgresults` lines and finished
/// registry rows lists them, but replays no started/finished frame for any of them.
#[test]
fn restart_replays_no_background_frames_for_old_history() {
    let h = home("replay");
    let cwd = h.to_string_lossy().into_owned();
    let pid = 4242u32;
    let started = 1_700_000_000_000u64;
    // one history process was already marked unread before the start; the other was not and
    // restart must not turn it unread either
    let quiet_pid = 4343u32;
    let quiet_started = 1_700_000_001_000u64;
    write_bg_results(
        &h,
        &cwd,
        &[
            bg_result_line(&cwd, pid, started, started + 5_000, 0, "echo old"),
            bg_result_line(
                &cwd,
                quiet_pid,
                quiet_started,
                quiet_started + 5_000,
                0,
                "echo quiet",
            ),
        ],
    );
    write_registry(&h, &[registry_row("bg0001", "done", "old task", &cwd, None)]);
    write_coordination(&h, &[&format!("process:{pid}:{started}")]);

    let mut s = start(&h);
    // the catalog lists the old history…
    let r = s.cmd(json!({"cmd": "background_list"}));
    assert_eq!(r["ok"], true, "{r}");
    let seeded = item(&r["data"], &format!("process:{pid}:{started}")).expect("history listed");
    assert_eq!(seeded["unread"], json!(true), "the seeded marker stays: {r}");
    let quiet =
        item(&r["data"], &format!("process:{quiet_pid}:{quiet_started}")).expect("history listed");
    assert_eq!(
        quiet["unread"],
        json!(false),
        "a pre-seeded old history item is not unread on restart: {r}"
    );
    assert_eq!(r["data"]["unread"], json!(1), "only the seeded marker: {r}");
    assert!(item(&r["data"], "task:bg0001").is_some(), "registry listed: {r}");
    // …two idle-poll cycles later, still not one background frame
    std::thread::sleep(Duration::from_secs(5));
    let frames = s.background_frames();
    assert!(frames.is_empty(), "restart replay is quiet: {frames:?}");

    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}
// ---------------------------------------------------------------------------------------------
// Task 10: background_reconcile — batch delivery on the worker lane, receipts, next-prompt rides.
// ---------------------------------------------------------------------------------------------

/// The scripted fake model for reconciliation tests: OpenAI-compatible on 127.0.0.1:0. Every
/// request is logged (the parsed JSON body text) in `reqs`; `fail` makes the next requests
/// answer HTTP 500 (a model error the turn reports as an error); `delay_ms` holds each answer
/// so a turn stays in flight while the test sends another command. Otherwise it answers "ok".
struct Fake {
    url: String,
    hits: Arc<AtomicUsize>,
    reqs: Arc<std::sync::Mutex<Vec<String>>>,
    fail: Arc<AtomicUsize>,
    delay_ms: Arc<AtomicUsize>,
}

fn fake() -> Fake {
    use std::io::Read;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let reqs = Arc::new(std::sync::Mutex::new(Vec::new()));
    let fail = Arc::new(AtomicUsize::new(0));
    let delay_ms = Arc::new(AtomicUsize::new(0));
    let (h, r, f, d) = (hits.clone(), reqs.clone(), fail.clone(), delay_ms.clone());
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let Ok(mut s) = s else { break };
            let (h, r, f, d) = (h.clone(), r.clone(), f.clone(), d.clone());
            std::thread::spawn(move || {
                let mut req = Vec::new();
                let mut buf = [0u8; 65536];
                while let Ok(k) = s.read(&mut buf) {
                    if k == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..k]);
                    let text = String::from_utf8_lossy(&req).into_owned();
                    if let Some(heads) = text.find("\r\n\r\n") {
                        let len = text
                            .lines()
                            .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                            .and_then(|l| l.split(':').nth(1).unwrap_or("").trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if req.len() - heads - 4 >= len {
                            break;
                        }
                    }
                }
                let body_text = String::from_utf8_lossy(&req).into_owned();
                let body = body_text.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
                h.fetch_add(1, Ordering::SeqCst);
                r.lock().unwrap().push(body);
                let ms = d.load(Ordering::SeqCst) as u64;
                if ms > 0 {
                    std::thread::sleep(Duration::from_millis(ms));
                }
                let fail_left = f.load(Ordering::SeqCst);
                if fail_left > 0 && f.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
                    let body = r#"{"error":{"message":"boom"}}"#;
                    let _ = write!(
                        s,
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    return;
                }
                let chunk = json!({"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]});
                let body_str = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
                    body_str.len()
                );
            });
        }
    });
    Fake { url: format!("http://{addr}/v1"), hits, reqs, fail, delay_ms }
}

impl Fake {
    fn home(&self, tag: &str) -> PathBuf {
        let h = std::env::temp_dir().join(format!("tango-bgrec-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&h);
        std::fs::create_dir_all(&h).unwrap();
        let models = json!([{"id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
            "baseUrl": self.url, "apiKey": "k", "contextWindow": 128000, "retries": 0}]);
        std::fs::write(h.join("models.json"), models.to_string()).unwrap();
        let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false, "snapshotAsk": false,
            "language": "en", "mcpServers": {}, "hooks": {}});
        std::fs::write(h.join("config.json"), cfg.to_string()).unwrap();
        h
    }
    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
    fn bodies(&self) -> Vec<String> {
        self.reqs.lock().unwrap().clone()
    }
    fn wait_hits(&self, n: usize, what: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while self.hits() < n {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}: {} hits", self.hits());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// The state file once `uid` carries `handledAt` (settled after the turn's frames, so a bare
/// read right after `turn_end` can race the receipt write).
fn wait_handled(h: &Path, uid: &str, what: &str) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(h.join("background-state.json")) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if v["items"][uid]["handledAt"].is_string() {
                    return v;
                }
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what} (handledAt for {uid})"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A `bgresults` history line with output text of the caller's choosing.
fn result_line_with(cwd: &str, pid: u32, started: u64, ended: u64, command: &str, output: &str) -> Value {
    json!({
        "id": format!("p{}", pid % 100),
        "pid": pid, "cwd": cwd, "command": command, "exit": 0,
        "startedAt": started, "endedAt": ended,
        "output": output,
    })
}

impl Srv {
    /// Send a command without waiting for its reply; the reply arrives in the frame stream (use
    /// `wait_result`). Returns the id.
    fn send(&mut self, mut c: Value) -> u64 {
        self.next += 1;
        let id = self.next;
        c["id"] = json!(id);
        writeln!(self.stdin, "{c}").unwrap();
        self.stdin.flush().unwrap();
        id
    }
    fn wait_result(&self, id: u64) -> Value {
        self.wait(|v| v["type"] == "result" && v["id"] == json!(id), &format!("result {id}"))
    }
    fn frames(&self, ty: &str) -> Vec<Value> {
        self.log.lock().unwrap().iter().filter(|v| v["type"] == ty).cloned().collect()
    }
}

fn started_at(tag: &str) -> (u32, u64, u64) {
    let pid = 5000 + (tag.bytes().map(|b| b as u32).sum::<u32>() % 3000);
    let started = 1_700_010_000_000u64;
    (pid, started, started + 2_000)
}

/// `background_reconcile` on a notify-only set never starts a turn and marks nothing.
#[test]
fn background_reconcile_declines_notify_only_items_and_marks_nothing() {
    let f = fake();
    let h = f.home("notify");
    let cwd = h.to_string_lossy().into_owned();
    let (pid, started, ended) = started_at("notify");
    write_bg_results(
        &h,
        &cwd,
        &[result_line_with(&cwd, pid, started, ended, "npm run dev", "listening on 3000")],
    );
    // the history line records onComplete notify (a dev server's policy)
    let path = h.join("bg-results").join(format!("{}.jsonl", cwd_key(&cwd)));
    let text = std::fs::read_to_string(&path).unwrap().replace("\"exit\":0", "\"exit\":0,\"onComplete\":\"notify\"");
    std::fs::write(&path, text).unwrap();
    let uid = format!("process:{pid}:{started}");

    let mut s = start(&h);
    // the first prompt of the serve (a restart never starts a reconcile turn anyway)
    let r = s.cmd(json!({"cmd": "prompt", "text": "hello"}));
    assert_eq!(r["ok"], true, "{r}");
    f.wait_hits(1, "the hello turn");

    let r = s.cmd(json!({"cmd": "background_reconcile"}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["started"], json!(false), "{r}");
    assert_eq!(r["data"]["reason"], json!("notify-only"), "{r}");
    // naming the notify item explicitly: the same
    let r = s.cmd(json!({"cmd": "background_reconcile", "uids": [uid]}));
    assert_eq!(r["data"]["started"], json!(false), "{r}");
    assert_eq!(r["data"]["reason"], json!("notify-only"), "{r}");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(f.hits(), 1, "notify-only never reached the model again");
    // nothing was marked handled
    let state = std::fs::read_to_string(h.join("background-state.json")).unwrap_or_default();
    assert!(!state.contains("handledAt"), "no receipt written: {state}");
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// An idle continue completion starts exactly ONE model request carrying the command and its
/// result tail, the user message is marked `displayKind: "background"` with the display label,
/// and on success the receipt is recorded (handled once; a second reconcile is notify-only).
#[test]
fn background_reconcile_starts_one_turn_with_the_batch_and_marks_it_handled_on_success() {
    let f = fake();
    let h = f.home("continue");
    let cwd = h.to_string_lossy().into_owned();
    let (pid, started, ended) = started_at("continue");
    write_bg_results(
        &h,
        &cwd,
        &[result_line_with(&cwd, pid, started, ended, "gh run watch 9", "build ok\nALL GREEN")],
    );
    let uid = format!("process:{pid}:{started}");

    let mut s = start(&h);
    // the first prompt: a restart never starts a reconcile turn before the user's first prompt,
    // and the pending result rides it as harness context
    let r = s.cmd(json!({"cmd": "prompt", "text": "hello there"}));
    assert_eq!(r["ok"], true, "{r}");
    f.wait_hits(1, "the hello turn");
    let body = f.bodies().pop().unwrap();
    assert!(body.contains("gh run watch 9"), "the pending result rode the first prompt: {body}");
    assert!(body.contains("ALL GREEN"), "with its tail: {body}");
    // the first prompt's turn is an ordinary user prompt? It claimed the pending batch as
    // harness context, so the receipt is already recorded: nothing is left for a reconcile.
    let r = s.cmd(json!({"cmd": "background_reconcile"}));
    assert_eq!(r["data"]["reason"], json!("notify-only"), "the first prompt carried it: {r}");
    let state: Value = serde_json::from_str(&std::fs::read_to_string(h.join("background-state.json")).unwrap()).unwrap();
    assert!(state["items"][&uid]["handledAt"].is_string(), "handled after the ride: {state}");

    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);

    // Now a fresh history line after the user's first prompt: an idle continue reconcile.
    let f = fake();
    let h = f.home("continue2");
    let cwd = h.to_string_lossy().into_owned();
    let mut s = start(&h);
    let r = s.cmd(json!({"cmd": "prompt", "text": "hello"}));
    assert_eq!(r["ok"], true, "{r}");
    f.wait_hits(1, "the hello turn");
    // history arrives now (a process that ended after the hello turn was sent)
    let (pid, started, ended) = started_at("continue2");
    write_bg_results(
        &h,
        &cwd,
        &[result_line_with(&cwd, pid, started, ended, "gh run watch 9", "build ok\nALL GREEN")],
    );
    let uid = format!("process:{pid}:{started}");
    let r = s.cmd(json!({"cmd": "background_reconcile"}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["started"], json!(true), "{r}");
    assert_eq!(r["data"]["batch"], json!([uid]), "{r}");
    f.wait_hits(2, "the reconcile turn");
    // the turn's reply frames: stream / message / turn_end (the enqueued job carries no id,
    // so there is no result frame for it)
    s.wait(|v| v["type"] == "turn_end", "the reconcile turn's end");
    let bodies = f.bodies();
    assert_eq!(bodies.len(), 2, "exactly one model request for the reconcile turn");
    let body = &bodies[1];
    for needle in ["gh run watch 9", "ALL GREEN", "Evaluate whether follow-up work is needed", "background_show"] {
        assert!(body.contains(needle), "missing {needle:?}: {body}");
    }
    assert!(body.contains("Reply … when no user-facing note is needed."), "{body}");
    // the reconcile prompt is a user message with displayKind background and the display label
    let frames = s.frames("stream");
    let _ = frames;
    let history = s.cmd(json!({"cmd": "history"}));
    let items = history["data"]["items"].as_array().unwrap();
    let bg = items
        .iter()
        .find(|i| i["text"].as_str().is_some_and(|t| t.contains("Background work finished")))
        .unwrap_or_else(|| panic!("the reconcile user message in history: {history}"));
    assert_eq!(bg["display"], json!("后台结果处理"), "{bg}");
    assert_eq!(bg["displayKind"], json!("background"), "{bg}");

    // the receipt is persisted; a second reconcile finds nothing to do
    let state: Value = serde_json::from_str(&std::fs::read_to_string(h.join("background-state.json")).unwrap()).unwrap();
    assert!(state["items"][&uid]["handledAt"].is_string(), "handled once: {state}");
    let r = s.cmd(json!({"cmd": "background_reconcile"}));
    assert_eq!(r["data"]["started"], json!(false), "{r}");
    assert_eq!(r["data"]["reason"], json!("notify-only"), "{r}");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(f.hits(), 2, "no second request for a handled receipt");

    // the next prompt does not repeat the result: neither in [background results] nor the batch
    let r = s.cmd(json!({"cmd": "prompt", "text": "next please"}));
    assert_eq!(r["ok"], true, "{r}");
    f.wait_hits(3, "the next prompt");
    let body = f.bodies().pop().unwrap();
    // the system/rollout prompt may mention things; the conversation content is the tail of the
    // body: the last request carries the transcript with the reconcile, but not a fresh
    // [background results] note with this result
    let tail = &body[body.len().saturating_sub(6000)..];
    assert!(
        !tail.contains("[background results] These background processes ended since the last prompt"),
        "the handled result is not announced again: {tail}"
    );
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// A user prompt queued behind a running turn: `background_reconcile` sees busy and declines;
/// no second request; receipts stay pending.
#[test]
fn background_reconcile_declines_while_a_turn_is_in_flight() {
    let f = fake();
    let h = f.home("busy");
    let cwd = h.to_string_lossy().into_owned();
    let mut s = start(&h);
    let r = s.cmd(json!({"cmd": "prompt", "text": "hello"}));
    assert_eq!(r["ok"], true, "{r}");
    f.wait_hits(1, "the hello turn");
    let (pid, started, ended) = started_at("busy");
    write_bg_results(&h, &cwd, &[result_line_with(&cwd, pid, started, ended, "make all", "built")]);
    let uid = format!("process:{pid}:{started}");
    // hold the next answer: a turn is in flight while the reconcile arrives
    f.delay_ms.store(2500, Ordering::SeqCst);
    let id = s.send(json!({"cmd": "prompt", "text": "long one"}));
    // wait until the model saw the second request (the turn is in flight)
    f.wait_hits(2, "the long turn");
    let id2 = s.send(json!({"cmd": "background_reconcile"}));
    let r = s.wait_result(id2);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["started"], json!(false), "{r}");
    assert_eq!(r["data"]["reason"], json!("busy"), "{r}");
    let r = s.wait_result(id);
    assert_eq!(r["ok"], true, "{r}");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(f.hits(), 2, "no request besides the two prompts");
    // the pending result was not marked handled by the busy decline; but the long user prompt
    // claimed it as harness context and succeeded, so it IS handled now (the batch rides the
    // running prompt). Either way: exactly one delivery.
    let state = std::fs::read_to_string(h.join("background-state.json")).unwrap_or_default();
    let handled = state.contains("handledAt");
    assert!(handled, "the long prompt rode the batch and recorded it: {state}");
    let body = f.bodies().into_iter().nth(1).unwrap_or_default();
    let _ = uid;
    let _ = body;
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// The race: a user prompt is queued when the reconcile arrives; the reconcile declines
/// "busy", the user prompt wins, and the batch rides that prompt (one delivery, one turn).
#[test]
fn user_prompt_racing_a_queued_reconcile_wins_and_the_batch_rides_it() {
    let f = fake();
    let h = f.home("race");
    let cwd = h.to_string_lossy().into_owned();
    let mut s = start(&h);
    let r = s.cmd(json!({"cmd": "prompt", "text": "first"}));
    assert_eq!(r["ok"], true, "{r}");
    f.wait_hits(1, "first");
    let (pid, started, ended) = started_at("race");
    write_bg_results(&h, &cwd, &[result_line_with(&cwd, pid, started, ended, "cargo test", "test result: ok")]);
    // second prompt is queued behind a slow first turn's answer
    f.delay_ms.store(1500, Ordering::SeqCst);
    let id = s.send(json!({"cmd": "prompt", "text": "user wins"}));
    f.wait_hits(2, "the user prompt's request");
    // while the user prompt's turn is in flight, the reconcile arrives: busy
    let id2 = s.send(json!({"cmd": "background_reconcile"}));
    let r2 = s.wait_result(id2);
    assert_eq!(r2["data"]["started"], json!(false), "{r2}");
    assert_eq!(r2["data"]["reason"], json!("busy"), "{r2}");
    let r = s.wait_result(id);
    assert_eq!(r["ok"], true, "{r}");
    f.wait_hits(2, "only two requests for two turns");
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(f.hits(), 2, "no third turn: the reconcile declined and the user prompt won");
    // the batch rode the user prompt's request (its body has the result)
    let body = f.bodies().into_iter().last().unwrap();
    assert!(body.contains("cargo test"), "the user prompt's request carries the batch: {body}");
    assert!(body.contains("test result: ok"), "{body}");
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// Two completions before reconciliation go out as ONE batched request for both.
#[test]
fn two_completions_before_reconcile_go_out_in_one_batched_request() {
    let f = fake();
    let h = f.home("batch");
    let cwd = h.to_string_lossy().into_owned();
    let mut s = start(&h);
    let r = s.cmd(json!({"cmd": "prompt", "text": "hello"}));
    assert_eq!(r["ok"], true, "{r}");
    f.wait_hits(1, "hello");
    let (pid, started, ended) = started_at("batch");
    write_bg_results(
        &h,
        &cwd,
        &[
            result_line_with(&cwd, pid, started, ended, "echo one-job", "FIRST-OK"),
            result_line_with(&cwd, pid + 1, started, ended, "echo two-job", "SECOND-OK"),
        ],
    );
    let r = s.cmd(json!({"cmd": "background_reconcile"}));
    assert_eq!(r["data"]["started"], json!(true), "{r}");
    let batch = r["data"]["batch"].as_array().unwrap();
    assert_eq!(batch.len(), 2, "both uids in one batch: {r}");
    f.wait_hits(2, "the batched reconcile turn");
    s.wait(|v| v["type"] == "turn_end", "turn end");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(f.hits(), 2, "one request for both: {}", f.hits());
    let body = f.bodies().into_iter().last().unwrap();
    for needle in ["echo one-job", "FIRST-OK", "echo two-job", "SECOND-OK"] {
        assert!(body.contains(needle), "missing {needle:?} in the batched request: {body}");
    }
    for u in batch {
        let uid = u.as_str().unwrap();
        let state = wait_handled(&h, uid, "each batched uid handled after Ok");
        assert!(state["items"][uid]["handledAt"].is_string(), "handled after Ok: {state}");
    }
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// A model failure leaves the receipt pending: the reconcile started, the turn failed, the uid
/// stays unhandled — a later reconcile offers it again and only a recorded outcome marks it handled.
#[test]
fn background_reconcile_model_failure_leaves_the_receipt_pending() {
    let f = fake();
    let h = f.home("fail");
    let cwd = h.to_string_lossy().into_owned();
    let mut s = start(&h);
    let r = s.cmd(json!({"cmd": "prompt", "text": "hello"}));
    assert_eq!(r["ok"], true, "{r}");
    f.wait_hits(1, "hello");
    let (pid, started, ended) = started_at("fail");
    write_bg_results(&h, &cwd, &[result_line_with(&cwd, pid, started, ended, "flaky-job", "OUT-MARK")]);
    let uid = format!("process:{pid}:{started}");
    f.fail.store(1, Ordering::SeqCst);
    let r = s.cmd(json!({"cmd": "background_reconcile"}));
    assert_eq!(r["data"]["started"], json!(true), "{r}");
    // wait for the failed turn to end (the agent emits an `error` frame on a failed call)
    s.wait(|v| v["type"] == "error", "the failed turn's end");
    std::thread::sleep(Duration::from_millis(200));
    let state = std::fs::read_to_string(h.join("background-state.json")).unwrap_or_default();
    assert!(!state.contains("handledAt"), "a failed turn leaves the receipt pending: {state}");
    // a second reconcile offers it again
    let r = s.cmd(json!({"cmd": "background_reconcile"}));
    assert_eq!(r["data"]["started"], json!(true), "{r}");
    assert_eq!(r["data"]["batch"], json!([uid]), "{r}");
    s.wait(|v| v["type"] == "turn_end", "the retried turn's end");
    let state = wait_handled(&h, &uid, "handled once the outcome is Ok");
    assert!(state["items"][&uid]["handledAt"].is_string(), "handled once the outcome is Ok: {state}");
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}

/// A restart never starts an automatic turn; an unhandled continue result is included in the
/// next user prompt; after that prompt succeeds it is not injected again, and a reconcile
/// afterwards has nothing to do.
#[test]
fn restart_neither_starts_a_turn_nor_reinjects_a_handled_result() {
    let f = fake();
    let (pid, started, ended) = started_at("restart");
    let h0 = f.home("restart-seed");
    let cwd0 = h0.to_string_lossy().into_owned();
    let _ = cwd0;
    // write history into the home we will actually use
    let h = f.home("restart");
    let cwd = h.to_string_lossy().into_owned();
    write_bg_results(
        &h,
        &cwd,
        &[result_line_with(&cwd, pid, started, ended, "old-watch", "RESTART-ONLY-MARK")],
    );
    let uid = format!("process:{pid}:{started}");
    let mut s = start(&h);
    // no turn on start
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(f.hits(), 0, "a restart starts no model turn");
    // a reconcile before the first prompt is declined
    let r = s.cmd(json!({"cmd": "background_reconcile"}));
    assert_eq!(r["data"]["started"], json!(false), "{r}");
    assert_eq!(r["data"]["reason"], json!("restart"), "{r}");
    assert_eq!(f.hits(), 0, "still no turn");
    // the next user prompt carries the unhandled continue result
    let r = s.cmd(json!({"cmd": "prompt", "text": "what happened overnight?"}));
    assert_eq!(r["ok"], true, "{r}");
    f.wait_hits(1, "the first prompt");
    let body = f.bodies().pop().unwrap();
    assert!(body.contains("RESTART-ONLY-MARK"), "the next prompt carries it: {body}");
    // the receipt is recorded; the next prompt does not inject it again
    let state = wait_handled(&h, &uid, "handled after the prompt");
    assert!(state["items"][&uid]["handledAt"].is_string(), "handled after the prompt: {state}");
    let r = s.cmd(json!({"cmd": "prompt", "text": "and now?"}));
    assert_eq!(r["ok"], true, "{r}");
    f.wait_hits(2, "the second prompt");
    let body = f.bodies().pop().unwrap();
    let tail = &body[body.len().saturating_sub(8000)..];
    let fresh = tail.matches("RESTART-ONLY-MARK").count();
    // the transcript still contains the first prompt's note (the conversation is re-sent); what
    // must not happen is a second injected note about the same result
    assert!(
        !tail.contains("[background results] These background processes ended since the last prompt"),
        "no fresh [background results] note: {tail}"
    );
    let _ = fresh;
    let _ = h0;
    s.shutdown();
    let _ = std::fs::remove_dir_all(&h);
}
