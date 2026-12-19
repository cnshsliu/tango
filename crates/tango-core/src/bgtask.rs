//! Port of src/core/bgtask.ts: background prompts, each in its own worktree with a one-shot serve child.
use serde_json::{json, Value};
use std::path::PathBuf;

fn registry_file() -> PathBuf {
    crate::paths::tango_dir().join("tasks-bg.json")
}
fn logs_dir() -> PathBuf {
    crate::paths::tango_dir().join("bg-logs")
}
fn now_iso() -> String {
    crate::session::iso_of(std::time::SystemTime::now())
}

pub fn read_all() -> Vec<Value> {
    std::fs::read_to_string(registry_file())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

fn write_all(tasks: &[Value]) -> Result<(), String> {
    std::fs::create_dir_all(crate::paths::tango_dir()).map_err(|e| e.to_string())?;
    let nonce: u64 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let tmp = PathBuf::from(format!(
        "{}.{}.{:x}.tmp",
        registry_file().to_string_lossy(),
        std::process::id(),
        nonce
    ));
    std::fs::write(
        &tmp,
        crate::worktrees::pretty(&Value::Array(tasks.to_vec())),
    )
    .map_err(|e| e.to_string())?;
    crate::fs_retry::rename_retry(&tmp, &registry_file()).map_err(|e| e.to_string())
}

pub fn find_task(id_or_name: &str) -> Option<Value> {
    read_all().into_iter().find(|t| {
        let id = t["id"].as_str().unwrap_or("");
        id == id_or_name || t["name"] == id_or_name || id.starts_with(id_or_name)
    })
}

/// Look a task up by its exact registry id (the `BgWorkItem::uid` is `task:<id>`). Unlike
/// [`find_task`], a prefix or a name never matches: a Background Center uid names one task.
pub fn find_by_id(id: &str) -> Option<Value> {
    read_all()
        .into_iter()
        .find(|t| t["id"].as_str().is_some_and(|x| x == id))
}

pub fn update_task(id: &str, patch: &Value) -> Result<(), String> {
    let mut tasks = read_all();
    let Some(t) = tasks.iter_mut().find(|x| x["id"] == id) else {
        return Ok(());
    };
    if let (Some(o), Some(p)) = (t.as_object_mut(), patch.as_object()) {
        for (k, v) in p {
            o.insert(k.clone(), v.clone());
        }
    }
    write_all(&tasks)
}

fn pid_of(t: &Value) -> u32 {
    t["pid"]
        .as_f64()
        .filter(|p| *p > 1.0 && p.fract() == 0.0)
        .map(|p| p as u32)
        .unwrap_or(0)
}

fn alive(t: &Value) -> bool {
    let pid = pid_of(t);
    pid > 1 && crate::liveness::pid_alive(pid)
}

/// The live process still looks like our child: a `serve` command line naming the worktree.
pub(crate) fn is_our_child(t: &Value) -> bool {
    let command = t["command"].as_str().unwrap_or("");
    let wt = t["worktree"].as_str().unwrap_or("");
    // Both must be present: an empty worktree makes `contains("")` match every serve process,
    // and a row with no command line proves nothing about what the pid is.
    if command.is_empty() || wt.is_empty() {
        return false;
    }
    crate::liveness::process_command_line(pid_of(t))
        .iter()
        .any(|c| c.contains("serve") && c.contains(wt))
}

/// The child's log: its session id (hello frame) and whether result #1 was ok.
pub fn parse_log(log_file: &str) -> (Option<String>, Option<bool>) {
    let Ok(src) = std::fs::read_to_string(log_file) else {
        return (None, None);
    };
    let (mut sid, mut ok) = (None, None);
    for line in src.split('\n') {
        if crate::jsstr::trim(line).is_empty() {
            continue;
        }
        let Ok(f) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if f["type"] == "hello" {
            if let Some(s) = f["sessionId"].as_str().filter(|s| !s.is_empty()) {
                sid = Some(s.to_string());
            }
        }
        if f["type"] == "result" && f["id"].as_f64() == Some(1.0) {
            ok = Some(f["ok"] == true);
        }
    }
    (sid, ok)
}

/// Mark dead running tasks done/failed and capture their session ids.
pub fn reconcile_tasks() -> Result<Vec<Value>, String> {
    let mut tasks = read_all();
    let mut changed = false;
    for t in tasks.iter_mut() {
        if t["status"] != "running" || alive(t) {
            continue;
        }
        let (sid, ok) = parse_log(t["logFile"].as_str().unwrap_or(""));
        let o = t.as_object_mut().unwrap();
        o.insert(
            "status".into(),
            json!(if ok == Some(true) { "done" } else { "failed" }),
        );
        if let Some(s) = sid {
            o.insert("sessionId".into(), json!(s));
        }
        o.insert("endedAt".into(), json!(now_iso()));
        changed = true;
    }
    if changed {
        write_all(&tasks)?;
    }
    Ok(tasks)
}

/// How to launch a serve: program plus leading args (e.g. a node entry). Default: this executable.
pub struct ServeLauncher {
    pub program: String,
    pub prefix: Vec<String>,
}

impl Default for ServeLauncher {
    fn default() -> Self {
        let exe = std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "tango".into());
        ServeLauncher {
            program: exe,
            prefix: vec![],
        }
    }
}

pub struct StartArgs<'a> {
    pub prompt: &'a str,
    pub name: &'a str,
    pub role_model: Option<&'a str>,
    pub main_cwd: &'a str,
    pub current_model: &'a str,
    pub parent: Option<&'a str>,
}

fn base36(mut n: u128) -> String {
    let d = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut s = Vec::new();
    loop {
        s.push(d[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    s.reverse();
    String::from_utf8(s).unwrap()
}

/// Create a worktree, spawn a one-shot serve in it (stdout+stderr → log), send the prompt, close stdin.
pub fn start_bg_task(args: &StartArgs, launcher: &ServeLauncher) -> Result<Value, String> {
    use std::io::Write;
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let rnd = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0) as u128
        ^ (std::process::id() as u128 * 7919);
    let tail = base36(rnd % (36 * 36 * 36) + 36 * 36 * 36);
    let seq = format!("{}{}", base36(ms), &tail[tail.len() - 3..]);
    let wt_name = format!("bg-{seq}");
    let entry = crate::worktrees::worktree_create(args.main_cwd, &wt_name, None)?;
    let wt_path = entry["path"].as_str().unwrap_or("").to_string();
    std::fs::create_dir_all(logs_dir()).map_err(|e| e.to_string())?;
    let log_file = logs_dir().join(format!("{wt_name}.jsonl"));
    let model = args.role_model.unwrap_or(args.current_model).to_string();
    let log = std::fs::File::create(&log_file).map_err(|e| e.to_string())?;
    let log2 = log.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(&launcher.program);
    cmd.args(&launcher.prefix)
        .args(["serve", "-m", &model, "--cwd", &wt_path])
        .current_dir(args.main_cwd);
    // never leak the parent's session identity; the child runs alone in its worktree in auto mode
    for k in ["TANGO_RESUME", "TANGO_MODE", "TANGO_MODEL"] {
        cmd.env_remove(k);
    }
    cmd.env("TANGO_MODE", "auto")
        .stdin(std::process::Stdio::piped())
        .stdout(log)
        .stderr(log2);
    crate::shell::detach_from_terminal(&mut cmd);
    let pid: i64 = match cmd.spawn() {
        Ok(mut child) => {
            let pid = child.id() as i64;
            if let Some(mut stdin) = child.stdin.take() {
                let _ = writeln!(
                    stdin,
                    "{}",
                    json!({ "id": 1, "cmd": "prompt", "text": args.prompt })
                );
            } // dropped: EOF, the child finishes the prompt then exits
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            pid
        }
        Err(_) => -1, // spawn failure: the log stays empty, reconcile marks failed
    };
    let mut task = json!({
        "id": seq, "name": if args.name.is_empty() { wt_name.clone() } else { args.name.to_string() }, "prompt": args.prompt,
        "worktree": wt_path, "worktreeName": wt_name, "pid": pid, "logFile": log_file.to_string_lossy(),
        "status": "running", "startedAt": now_iso(), "model": model,
        "command": format!("{} serve --cwd {}", launcher.program, wt_path),
    });
    if let Some(p) = args.parent {
        task["parent"] = json!(p);
    }
    let mut all = read_all();
    all.push(task.clone());
    write_all(&all)?;
    Ok(task)
}

/// Stop a running task: the child is killed only when the live process is still our own serve
/// child (`is_our_child`), then the row is marked stopped. A task that already ended is returned
/// as it is — stopping never touches a finished one, and never kills a pid that is not ours.
pub fn stop_task(id: &str) -> Result<Value, String> {
    let task = find_task(id).ok_or_else(|| format!("no such task: {id}"))?;
    if task["status"] != "running" {
        return Ok(task);
    }
    if alive(&task) && is_our_child(&task) {
        crate::shell::kill_process_tree_sig(pid_of(&task), 15);
    }
    let tid = task["id"].as_str().unwrap_or("").to_string();
    update_task(&tid, &json!({ "status": "stopped", "endedAt": now_iso() }))?;
    find_task(&tid).ok_or_else(|| format!("no such task: {id}"))
}

/// [`stop_task`] for an exact registry id (a Background Center `task:<id>` uid): no prefix or
/// name match, so one uid can never stop another task.
pub fn stop_by_id(id: &str) -> Result<Value, String> {
    let task = find_by_id(id).ok_or_else(|| format!("no such task: {id}"))?;
    if task["status"] != "running" {
        return Ok(task);
    }
    if alive(&task) && is_our_child(&task) {
        crate::shell::kill_process_tree_sig(pid_of(&task), 15);
    }
    update_task(id, &json!({ "status": "stopped", "endedAt": now_iso() }))?;
    find_by_id(id).ok_or_else(|| format!("no such task: {id}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(unix)]
    #[test]
    fn is_our_child_never_matches_a_row_without_a_worktree_or_command() {
        // A process whose command line contains `serve` (as every tango serve does) but is not
        // the child of any worktree.
        let mut child = std::process::Command::new("sh")
            .args(["-c", "sleep 30; echo tango serve"])
            .spawn()
            .unwrap();
        let pid = child.id() as i64;
        let row = |worktree: Value, command: &str| {
            json!({"pid": pid, "command": command, "worktree": worktree})
        };
        // Wait for ps to show the child's command line.
        let mut seen = false;
        for _ in 0..20 {
            if crate::liveness::process_command_line(child.id())
                .iter()
                .any(|c| c.contains("serve"))
            {
                seen = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(seen, "fixture process command line should contain serve");
        assert!(
            !is_our_child(&row(json!(""), "tango serve --cwd /x")),
            "an empty worktree must not match every serve process"
        );
        assert!(!is_our_child(&row(Value::Null, "tango serve --cwd /x")));
        assert!(!is_our_child(&row(json!("/w"), "")), "an empty command proves nothing");
        assert!(
            !is_our_child(&row(json!("/w"), "tango serve --cwd /w")),
            "a serve command line that does not name the worktree is not our child"
        );
        let _ = child.kill();
        let _ = child.wait();
    }
}
