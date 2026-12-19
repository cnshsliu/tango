//! End to end: the /hygiene manager's commands against the real serve. The list carries every
//! skill (idle, closed, active) with scope and description; the threshold is adjustable at
//! runtime; close-all / open-all are mirrors; the reminder snooze toggles both ways.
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

fn skill(home: &std::path::Path, dir: &str, name: &str, desc: &str) {
    let d = home.join("skills").join(dir);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {desc}\n---\n\nbody\n"),
    )
    .unwrap();
}

fn start() -> (Fixture, Child, mpsc::Receiver<Value>) {
    let tag = format!("{}-{}", std::process::id(), now_ms());
    let base = std::env::temp_dir();
    let home = base.join(format!("tango-hygiene-home-{tag}"));
    let ws = base.join(format!("tango-hygiene-ws-{tag}"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    skill(&home, "old-skill", "old-skill", "an old global skill");
    skill(&home, "fresh-skill", "fresh-skill", "a fresh global skill");
    let proj = ws.join(".tango").join("skills").join("proj-skill");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join("SKILL.md"),
        "---\nname: proj-skill\ndescription: a project skill\n---\n\nbody\n",
    )
    .unwrap();
    // old-skill last used 20 days ago; fresh-skill seen a day ago (startup mark_seen keeps it)
    std::fs::write(
        home.join("usage.json"),
        serde_json::to_vec(&json!({
            "skills": {"old-skill": now_ms() - 20 * 86_400_000},
            "mcp": {},
            "seen": {"skills": {"fresh-skill": now_ms() - 86_400_000}, "mcp": {}}
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        home.join("models.json"),
        serde_json::to_vec(&json!([{
            "id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
            "baseUrl": "http://127.0.0.1:1/v1", "apiKey": "test-key", "contextWindow": 128000,
            "maxTokens": 64, "retries": 0, "cost": {"input": 0, "output": 0}
        }]))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        home.join("config.json"),
        serde_json::to_vec(&json!({
            "model": "mock/mock", "predictNext": false, "autocompact": "off", "retries": 0,
            "mcpServers": {"srv": {"enabled": false, "command": "true"}},
            "warming": false, "lspDiagnostics": false, "snapshotAsk": false, "language": "en"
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

fn config(home: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap()).unwrap()
}

#[test]
fn serve_hygiene_manages_skills_end_to_end() {
    let (fx, mut serve, rx) = start();
    let mut stdin = serve.stdin.take().unwrap();
    wait_for(&rx, |v| v["type"] == "hello", "hello");

    // the list: every skill with scope + description, the idle flag, and the closed MCP server
    cmd(&mut stdin, 1, "hygiene", json!({}));
    let d = result(&rx, 1)["data"].clone();
    assert_eq!(d["days"], 14);
    assert_eq!(d["snoozed"], false);
    let items = d["items"].as_array().unwrap();
    let find = |name: &str| {
        items
            .iter()
            .find(|i| i["name"] == name)
            .unwrap_or_else(|| panic!("no item {name} in {items:?}"))
            .clone()
    };
    let old = find("old-skill");
    assert_eq!(old["stale"], true, "20 days idle ≥ 14");
    assert_eq!(old["scope"], "global");
    assert_eq!(old["description"], "an old global skill");
    assert!(old["path"].as_str().unwrap().ends_with("old-skill/SKILL.md"));
    assert_eq!(find("fresh-skill")["stale"], false);
    assert_eq!(find("fresh-skill")["days"], 1);
    assert_eq!(find("proj-skill")["scope"], "project");
    assert_eq!(find("srv")["enabled"], false);
    assert_eq!(find("srv")["kind"], "mcp");

    // the threshold moves at runtime and re-flags the list; the setting persists
    cmd(&mut stdin, 2, "hygiene_days", json!({"days": 30}));
    let d = result(&rx, 2)["data"].clone();
    assert_eq!(d["days"], 30);
    let old = d["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == "old-skill")
        .unwrap()
        .clone();
    assert_eq!(old["stale"], false, "20 days idle < 30");
    assert_eq!(config(&fx.home)["hygieneDays"], 30);
    // out of range is refused, the threshold unchanged
    cmd(&mut stdin, 3, "hygiene_days", json!({"days": 0}));
    let r = result(&rx, 3);
    assert_eq!(r["ok"], false);
    assert_eq!(config(&fx.home)["hygieneDays"], 30);

    // close-all at a threshold that flags old-skill, then open-all brings everything back
    cmd(&mut stdin, 4, "hygiene_days", json!({"days": 7}));
    result(&rx, 4);
    cmd(&mut stdin, 5, "hygiene_close_all", json!({}));
    let d = result(&rx, 5)["data"].clone();
    assert_eq!(d["closed"], 1, "only old-skill is idle: {d}");
    assert!(config(&fx.home)["disabledSkills"]
        .as_array()
        .unwrap()
        .contains(&json!("old-skill")));
    cmd(&mut stdin, 6, "hygiene_open_all", json!({}));
    let d = result(&rx, 6)["data"].clone();
    assert_eq!(d["opened"], 2, "the skill and the closed MCP server: {d}");
    assert_eq!(d["restart"], true, "an MCP server came back");
    let cfg = config(&fx.home);
    assert_eq!(cfg["disabledSkills"].as_array().unwrap().len(), 0);
    assert_eq!(cfg["mcpServers"]["srv"]["enabled"], true);

    // a single skill toggle, both directions
    cmd(
        &mut stdin,
        7,
        "hygiene_set",
        json!({"kind": "skill", "name": "fresh-skill", "enabled": false}),
    );
    result(&rx, 7);
    assert!(config(&fx.home)["disabledSkills"]
        .as_array()
        .unwrap()
        .contains(&json!("fresh-skill")));
    cmd(
        &mut stdin,
        8,
        "hygiene_set",
        json!({"kind": "skill", "name": "fresh-skill", "enabled": true}),
    );
    result(&rx, 8);
    assert!(!config(&fx.home)["disabledSkills"]
        .as_array()
        .unwrap()
        .contains(&json!("fresh-skill")));

    // the reminder snooze toggles both ways and persists
    cmd(&mut stdin, 9, "hygiene_snooze", json!({}));
    assert_eq!(result(&rx, 9)["data"]["snoozed"], true);
    assert_eq!(config(&fx.home)["hygieneSnooze"], true);
    cmd(&mut stdin, 10, "hygiene_snooze", json!({"snoozed": false}));
    assert_eq!(result(&rx, 10)["data"]["snoozed"], false);
    assert_eq!(config(&fx.home)["hygieneSnooze"], false);

    let _ = writeln!(
        stdin,
        "{}",
        json!({"id": 11, "cmd": "shutdown", "reason": "exit"})
    );
    let _ = stdin.flush();
    let _ = serve.wait();
}