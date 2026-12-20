//! End to end: `shutdown` with `discard` — what `/exit --discard` and `/exit --purge` send.
//! The session is closed and its lock released first, then its file goes to the recycle bin
//! (undoable, with a manifest entry) or is deleted for good. Without `discard`, or with a
//! value it does not know, the session file stays as it always did.
#![cfg(unix)]
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const SESSION: &str = "eeee0000-0000-4000-8000-000000000001";

struct Fixture {
    home: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn write_session(home: &Path) {
    let dir = home.join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let lines = [
        json!({"kind": "meta", "id": SESSION, "cwd": home.to_string_lossy(), "model": "mock/mock"}),
        json!({"kind": "message", "message": {"role": "user",
            "content": [{"type": "text", "text": "hello"}]}}),
        json!({"kind": "message", "message": {"role": "assistant",
            "content": [{"type": "text", "text": "hi"}]}}),
    ];
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(dir.join(format!("{SESSION}.jsonl")), text).unwrap();
}

fn start(tag: &str) -> (Fixture, Child, mpsc::Receiver<Value>) {
    let home = std::env::temp_dir().join(format!("tango-discard-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let model = json!([{"id": "mock/mock", "provider": "mock", "model": "mock",
        "api": "anthropic-messages", "baseUrl": "http://127.0.0.1:1/v1",
        "apiKey": "k", "contextWindow": 128000, "maxTokens": 4096, "retries": 0}]);
    std::fs::write(home.join("models.json"), model.to_string()).unwrap();
    let cfg = json!({"model": "mock/mock", "predictNext": false, "warming": false,
        "snapshotAsk": false, "language": "en", "mcpServers": {}, "hooks": {}});
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();
    write_session(&home);

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tango-serve"));
    cmd.arg("--cwd")
        .arg(&home)
        .args(["-m", "mock/mock", "-r", SESSION])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home)
        .env("TANGO_HOME", &home)
        .env("TANGO_MODE", "auto")
        .env_remove("TANGO_RESUME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str(&line) {
                let _ = tx.send(v);
            }
        }
    });
    (Fixture { home }, child, rx)
}

fn wait(rx: &mpsc::Receiver<Value>, is: &dyn Fn(&Value) -> bool, what: &str) -> Value {
    loop {
        let v = rx
            .recv_timeout(Duration::from_secs(20))
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
        if is(&v) {
            return v;
        }
    }
}

/// Start serve on the fixture session and shut it down with `discard` (None: plain shutdown).
/// Returns once serve answered the shutdown and exited.
fn shutdown_with(tag: &str, discard: Option<&str>) -> (Fixture, Child) {
    let (fx, mut child, rx) = start(tag);
    let mut stdin = child.stdin.take().unwrap();
    let hello = wait(&rx, &|v| v["type"] == "hello", "hello");
    assert_eq!(hello["sessionId"], SESSION, "the fixture session was resumed: {hello}");
    let mut frame = json!({"id": 1, "cmd": "shutdown", "reason": "exit"});
    if let Some(d) = discard {
        frame["discard"] = json!(d);
    }
    writeln!(stdin, "{frame}").unwrap();
    stdin.flush().unwrap();
    let res = wait(
        &rx,
        &|v| v["type"] == "result" && v["id"] == 1,
        "the shutdown result",
    );
    assert_eq!(res["ok"], true, "{res}");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        assert!(std::time::Instant::now() < deadline, "serve did not exit after shutdown");
        std::thread::sleep(Duration::from_millis(20));
    }
    (fx, child)
}

#[test]
fn discard_trash_moves_the_exiting_session_to_the_recycle_bin() {
    let (fx, _child) = shutdown_with("trash", Some("trash"));
    let dir = fx.home.join("sessions");
    assert!(!dir.join(format!("{SESSION}.jsonl")).exists(), "left the sessions dir");
    assert!(
        dir.join(".trash").join(format!("{SESSION}.jsonl")).is_file(),
        "moved to the recycle bin"
    );
    let manifest: Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join(".trash").join("manifest.json")).unwrap(),
    )
    .unwrap();
    let last = manifest["ops"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["op"], "trash", "{last}");
    assert!(
        last["ids"].as_array().unwrap().iter().any(|i| i["id"] == SESSION),
        "{last}"
    );
}

#[test]
fn discard_purge_deletes_the_exiting_session_for_good() {
    let (fx, _child) = shutdown_with("purge", Some("purge"));
    let dir = fx.home.join("sessions");
    assert!(!dir.join(format!("{SESSION}.jsonl")).exists(), "left the sessions dir");
    assert!(
        !dir.join(".trash").join(format!("{SESSION}.jsonl")).exists(),
        "nothing in the recycle bin"
    );
    let manifest: Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join(".trash").join("manifest.json")).unwrap(),
    )
    .unwrap();
    let last = manifest["ops"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["op"], "purge", "{last}");
}

#[test]
fn a_plain_shutdown_keeps_the_session_file() {
    let (fx, _child) = shutdown_with("keep", None);
    let dir = fx.home.join("sessions");
    assert!(dir.join(format!("{SESSION}.jsonl")).is_file(), "the session stays");
    assert!(!dir.join(".trash").exists(), "nothing was trashed");
}

#[test]
fn an_unknown_discard_value_is_ignored_and_keeps_the_session() {
    let (fx, _child) = shutdown_with("bogus", Some("bogus"));
    let dir = fx.home.join("sessions");
    assert!(dir.join(format!("{SESSION}.jsonl")).is_file(), "the session stays");
    assert!(!dir.join(".trash").exists(), "nothing was trashed");
}
