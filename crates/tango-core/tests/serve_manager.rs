//! End to end: the session manager's serve commands against the real serve. The list carries
//! idle days, live state and the manager columns; filtering + pagination work; trash moves
//! files and undo brings them back; bulk actions respect the guard rails.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Fixture {
    home: PathBuf,
    ws: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
        let _ = std::fs::remove_dir_all(&self.ws);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn days_ago(days: u64) -> String {
    let t = SystemTime::now() - Duration::from_secs(days * 86_400 + 3600);
    let d = t.duration_since(UNIX_EPOCH).unwrap().as_secs();
    // civil-from-days, enough for the 2020s
    let days = d / 86_400;
    let (mut y, mut m, mut da) = (1970, 1, 1);
    let mut left = days as i64;
    loop {
        let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let ml = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][m - 1];
        if left < ml {
            da += left as i32;
            break;
        }
        left -= ml;
        m += 1;
        if m > 12 {
            m = 1;
            y += 1;
        }
    }
    let rem = d % 86_400;
    format!(
        "{y:04}-{m:02}-{da:02}T{:02}:{:02}:{:02}.000Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn write_session(dir: &std::path::Path, id: &str, cwd: &str, created: &str, last: &str) {
    let meta = json!({"kind":"meta","id":id,"createdAt":created,"cwd":cwd,"branch":"main"});
    let msgs = [
        json!({"kind":"message","ts":last,"message":{"role":"user","content":[{"type":"text","text":format!("topic {id}")}]}}),
        json!({"kind":"message","ts":last,"message":{"role":"assistant","model":"mock/mock","usage":{"input":100,"output":50},
            "content":[{"type":"text","text":"ok"}]}}),
    ];
    let mut body = serde_json::to_string(&meta).unwrap() + "\n";
    for m in msgs {
        body += &(serde_json::to_string(&m).unwrap() + "\n");
    }
    std::fs::write(dir.join(format!("{id}.jsonl")), body).unwrap();
}

fn start() -> (Fixture, Child, mpsc::Receiver<Value>) {
    let tag = format!("{}-{}", std::process::id(), now_ms());
    let base = std::env::temp_dir();
    let home = base.join(format!("tango-manager-home-{tag}"));
    let ws = base.join(format!("tango-manager-ws-{tag}"));
    let sessions = home.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let old = days_ago(20);
    let old2 = days_ago(15);
    let fresh = days_ago(0);
    // three old sessions across two projects, one fresh, one pinned old one
    write_session(&sessions, "aaaa0000-0000-4000-8000-000000000001", "/w/one", &old, &old);
    write_session(&sessions, "aaaa0000-0000-4000-8000-000000000002", "/w/one", &old2, &old2);
    write_session(&sessions, "bbbb0000-0000-4000-8000-000000000003", "/w/two", &old, &old);
    write_session(&sessions, "cccc0000-0000-4000-8000-000000000004", "/w/three", &old, &old);
    write_session(&sessions, "dddd0000-0000-4000-8000-000000000005", "/w/four", &fresh, &fresh);
    std::fs::write(
        sessions.join("overlay.json"),
        json!({"pinned":{"cccc0000-0000-4000-8000-000000000004":true},"archived":{},"tags":{}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        home.join("models.json"),
        serde_json::to_vec(&json!([{
            "id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
            "baseUrl": "http://127.0.0.1:1/v1", "apiKey": "test-key", "contextWindow": 128000,
            "maxTokens": 64, "retries": 0, "cost": {"input": 1.0, "output": 2.0}
        }]))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        home.join("config.json"),
        serde_json::to_vec(&json!({
            "model": "mock/mock", "predictNext": false, "autocompact": "off", "retries": 0,
            "mcpServers": {}, "warming": false, "lspDiagnostics": false, "snapshotAsk": false,
            "language": "en"
        }))
        .unwrap(),
    )
    .unwrap();
    let serve_bin = env!("CARGO_BIN_EXE_tango-serve");
    let mut child = Command::new(serve_bin)
        .arg("--cwd")
        .arg(&ws)
        .args(["-m", "mock/mock"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home)
        .env("TANGO_HOME", &home)
        .env("TANGO_MODE", "auto")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(
            std::fs::File::create(home.join("serve.err")).unwrap(),
        ))
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    (Fixture { home, ws }, child, rx)
}

fn wait_for(rx: &mpsc::Receiver<Value>, mut is: impl FnMut(&Value) -> bool, what: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let v = match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(v) => v,
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
            Err(_) => panic!("timed out waiting for {what}"),
        };
        if is(&v) {
            return v;
        }
    }
}

fn cmd(stdin: &mut impl Write, id: u64, name: &str, args: Value) {
    let mut frame = json!({"id": id, "cmd": name});
    for (k, v) in args.as_object().unwrap() {
        frame[k] = v.clone();
    }
    writeln!(stdin, "{frame}").unwrap();
    stdin.flush().unwrap();
}

fn result(rx: &mpsc::Receiver<Value>, id: u64) -> Value {
    wait_for(
        rx,
        |v| v["type"] == "result" && v["id"] == id,
        &format!("result {id}"),
    )
}

const A1: &str = "aaaa0000-0000-4000-8000-000000000001";
const A2: &str = "aaaa0000-0000-4000-8000-000000000002";
const B3: &str = "bbbb0000-0000-4000-8000-000000000003";
const C4: &str = "cccc0000-0000-4000-8000-000000000004";

#[test]
fn serve_session_manager_end_to_end() {
    let (fx, mut serve, rx) = start();
    let mut stdin = serve.stdin.take().unwrap();
    wait_for(&rx, |v| v["type"] == "hello", "hello");

    // the plain list still answers with the old frame shape plus the manager columns
    cmd(&mut stdin, 1, "sessions", json!({}));
    let d = result(&rx, 1)["data"].clone();
    let rows = d["sessions"].as_array().unwrap();
    assert_eq!(d["total"], 5, "five fixtures (the fresh serve has not been prompted yet)");
    assert_eq!(rows.len(), 5);
    let a1 = rows.iter().find(|r| r["id"] == A1).unwrap();
    assert!(a1["idleDays"].as_f64().unwrap() >= 19.0, "{a1}");
    assert_eq!(a1["costKnown"], true);
    assert!(a1["costUsd"].as_f64().unwrap() > 0.0, "{a1}");
    assert_eq!(a1["tokens"]["input"], 100);
    let c4 = rows.iter().find(|r| r["id"] == C4).unwrap();
    assert_eq!(c4["pinned"], true);

    // idle filter + pagination
    cmd(&mut stdin, 2, "sessions", json!({"idleDays": 7, "limit": 2, "sort": "created"}));
    let d2 = result(&rx, 2)["data"].clone();
    assert_eq!(d2["total"], 4, "four idle sessions (the fresh one and current are out)");
    assert_eq!(d2["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(d2["limit"], 2);
    cmd(&mut stdin, 3, "sessions", json!({"idleDays": 7, "limit": 2, "offset": 2, "sort": "created"}));
    let d3 = result(&rx, 3)["data"].clone();
    assert_eq!(d3["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(d3["offset"], 2);
    // state filters
    cmd(&mut stdin, 4, "sessions", json!({"state": "pinned"}));
    let d4 = result(&rx, 4)["data"].clone();
    assert_eq!(d4["total"], 1);
    assert_eq!(d4["sessions"][0]["id"], C4);
    cmd(&mut stdin, 5, "sessions", json!({"state": "live"}));
    let d5 = result(&rx, 5)["data"].clone();
    assert_eq!(d5["total"], 0, "none of the fixtures holds a lock");

    // detail
    cmd(&mut stdin, 6, "session_detail", json!({"session": A1}));
    let det = result(&rx, 6)["data"]["session"].clone();
    assert_eq!(det["id"], A1);
    assert_eq!(det["messages"], 2);
    assert!(det["path"].as_str().unwrap().ends_with(&format!("{A1}.jsonl")));
    assert_eq!(det["snapshots"], 0);

    // tags, pin, archive
    cmd(&mut stdin, 7, "session_tags", json!({"session": A1, "tags": ["tknet", "old"]}));
    assert_eq!(result(&rx, 7)["data"]["tags"], json!(["tknet", "old"]));
    cmd(&mut stdin, 8, "session_archive", json!({"session": A1, "archived": true}));
    assert_eq!(result(&rx, 8)["data"]["archived"], true);
    cmd(&mut stdin, 9, "sessions", json!({}));
    let d9 = result(&rx, 9)["data"].clone();
    assert!(d9["sessions"].as_array().unwrap().iter().all(|r| r["id"] != A1), "archived hidden by default");
    cmd(&mut stdin, 10, "sessions", json!({"state": "archived"}));
    assert_eq!(result(&rx, 10)["data"]["total"], 1);
    // undo the archive
    cmd(&mut stdin, 11, "session_undo", json!({}));
    let u = result(&rx, 11)["data"].clone();
    assert_eq!(u["op"], "archive");

    // trash one, see it in the trash, restore it
    cmd(&mut stdin, 12, "session_trash", json!({"sessions": [B3]}));
    assert_eq!(result(&rx, 12)["data"]["moved"], 1);
    cmd(&mut stdin, 13, "sessions", json!({"state": "trash"}));
    let d13 = result(&rx, 13)["data"].clone();
    assert_eq!(d13["total"], 1);
    assert_eq!(d13["sessions"][0]["id"], B3);
    cmd(&mut stdin, 14, "session_undo", json!({}));
    assert_eq!(result(&rx, 14)["data"]["restored"], 1);
    cmd(&mut stdin, 15, "sessions", json!({}));
    assert!(result(&rx, 15)["data"]["sessions"].as_array().unwrap().iter().any(|r| r["id"] == B3));

    // bulk dry run: everything idle ≥ 7 days, guarded (current session is not idle; pinned C4 excluded)
    cmd(&mut stdin, 16, "sessions_bulk", json!({"action": "trash", "idleDays": 7}));
    let plan = result(&rx, 16)["data"].clone();
    assert_eq!(plan["dryRun"], true);
    assert_eq!(plan["matched"], 4);
    assert_eq!(plan["selected"], 1, "pinned C4 and the newest of each project (A2, B3) are kept");
    assert_eq!(
        plan["excluded"],
        json!([{"reason": "pinned", "count": 1}, {"reason": "latest", "count": 2}])
    );
    assert_eq!(plan["sample"], json!([A1]));
    // do it: trash A1
    cmd(&mut stdin, 17, "sessions_bulk", json!({"action": "trash", "idleDays": 7, "dryRun": false}));
    let r17 = result(&rx, 17)["data"].clone();
    assert_eq!(r17["trashed"], 1);
    assert!(!fx.home.join("sessions").join(format!("{A1}.jsonl")).exists());
    assert!(fx.home.join("sessions").join(format!("{B3}.jsonl")).exists(), "project's newest kept");
    assert!(fx.home.join("sessions").join(format!("{C4}.jsonl")).exists(), "pinned kept");
    // undo the whole bulk
    cmd(&mut stdin, 18, "session_undo", json!({}));
    assert_eq!(result(&rx, 18)["data"]["restored"], 1);
    assert!(fx.home.join("sessions").join(format!("{A1}.jsonl")).exists());
    // without the per-project guard the whole idle set goes
    cmd(&mut stdin, 181, "sessions_bulk", json!({"action": "trash", "idleDays": 7, "dryRun": false, "keepLatest": false}));
    let r181 = result(&rx, 181)["data"].clone();
    assert_eq!(r181["trashed"], 3, "A1, A2, B3; C4 pinned");
    assert!(fx.home.join("sessions").join(format!("{A2}.jsonl")).exists() == false);
    cmd(&mut stdin, 182, "session_undo", json!({}));
    assert_eq!(result(&rx, 182)["data"]["restored"], 3);

    // permanent delete: a pinned session is refused, a plain one goes
    cmd(&mut stdin, 19, "session_purge", json!({"sessions": [C4, A1]}));
    let r19 = result(&rx, 19)["data"].clone();
    assert_eq!(r19["purged"], 1);
    assert!(r19["excluded"].as_array().unwrap().iter().any(|e| e["reason"] == "pinned"));
    assert!(!fx.home.join("sessions").join(format!("{A1}.jsonl")).exists());
    assert!(fx.home.join("sessions").join(format!("{C4}.jsonl")).exists());

    let _ = serve.kill();
    let _ = serve.wait();
}
