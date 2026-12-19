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
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                let _ = tx.send(v);
            }
        }
    });
    let s = Srv {
        child,
        stdin,
        rx,
        next: 0,
    };
    let hello = s.wait(|v| v["type"] == "hello", "hello");
    assert!(hello["sessionId"].as_str().is_some(), "{hello}");
    s
}

impl Srv {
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

/// An OpenAI-compatible endpoint that ends every turn with "ok" (or, on the first request of a
/// prompt containing `start it`, launches one background sleep). `hits` counts model requests.
fn fake_model(hits: Arc<AtomicUsize>) -> String {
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
                    json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "bash", "arguments": json!({"command": "sleep 30", "background": true}).to_string()}}]})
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
/// the fake endpoint, nothing else. Fixtures are written into it by each test.
fn home(tag: &str) -> PathBuf {
    let h = std::env::temp_dir().join(format!("tango-bgcenter-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&h);
    std::fs::create_dir_all(&h).unwrap();
    let url = fake_model(Arc::new(AtomicUsize::new(0)));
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