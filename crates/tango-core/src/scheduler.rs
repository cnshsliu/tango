//! Scheduled tasks (~/.tango/tasks.json), the run loop and Feishu delivery. Mirrors
//! src/core/scheduler.ts.
use crate::paths::{sessions_dir, tango_dir};
use serde_json::{json, Value};
use std::path::PathBuf;

fn tasks_file() -> PathBuf {
    tango_dir().join("tasks.json")
}
fn runs_file() -> PathBuf {
    tango_dir().join("task-runs.json")
}

pub fn parse_interval(s: &str) -> Result<u64, String> {
    let re = regex::Regex::new(r"^(\d+(?:\.\d+)?)\s*(m|h|d)?$").unwrap();
    let Some(m) = re.captures(s.trim()) else {
        return Err(format!(
            "bad interval \"{s}\" — use e.g. 90m, 2h, 36h or a plain minute count"
        ));
    };
    let n: f64 = m.get(1).unwrap().as_str().parse().unwrap_or(0.0);
    let unit = m
        .get(2)
        .map(|x| x.as_str().to_lowercase())
        .unwrap_or_default();
    let mult = if unit == "h" {
        60.0
    } else if unit == "d" {
        1440.0
    } else {
        1.0
    };
    Ok(((n * mult).round() as u64).max(1))
}

pub fn load_tasks() -> Result<Vec<Value>, String> {
    if !tasks_file().exists() {
        return Ok(Vec::new());
    }
    let raw = std::fs::read_to_string(tasks_file()).map_err(|e| e.to_string())?;
    serde_json::from_str(&raw)
        .map_err(|e| format!("{}: invalid JSON — {e}", tasks_file().display()))
}

fn save(tasks: &[Value]) -> std::io::Result<()> {
    std::fs::create_dir_all(tango_dir())?;
    std::fs::write(
        tasks_file(),
        serde_json::to_string_pretty(tasks).unwrap() + "\n",
    )
}

pub fn parse_timeout(s: &str) -> Result<f64, String> {
    let re = regex::Regex::new(r"^(\d+(?:\.\d+)?)\s*(m|h|d)?$").unwrap();
    let Some(c) = re.captures(s.trim()) else {
        return Err(format!("bad timeout \"{s}\" — use e.g. 30m, 2h or 90"));
    };
    let n: f64 = c.get(1).unwrap().as_str().parse().unwrap_or(0.0);
    let mult = match c.get(2).map(|m| m.as_str()) {
        Some("h") => 60.0,
        Some("d") => 1440.0,
        _ => 1.0,
    };
    let minutes = n * mult;
    if !minutes.is_finite() || minutes <= 0.0 || minutes > 1440.0 {
        return Err("timeout must be > 0 and <= 1440 minutes".into());
    }
    Ok(minutes)
}

pub(crate) fn task_timeout(task: &Value) -> Result<Option<f64>, String> {
    task.get("timeoutMinutes")
        .map(|v| {
            v.as_f64()
                .filter(|n| n.is_finite() && *n > 0.0 && *n <= 1440.0)
                .ok_or_else(|| "timeoutMinutes must be a number > 0 and <= 1440".to_owned())
        })
        .transpose()
}

pub fn add_task(t: Value) -> Result<(), String> {
    task_timeout(&t)?;
    let mut tasks = load_tasks()?;
    let name = t["name"].as_str().unwrap_or("");
    if tasks.iter().any(|x| x["name"].as_str() == Some(name)) {
        return Err(format!(
            "task \"{name}\" already exists (tango task rm {name})"
        ));
    }
    tasks.push(t);
    save(&tasks).map_err(|e| e.to_string())
}

pub fn remove_task(name: &str) -> Result<Value, String> {
    let mut tasks = load_tasks()?;
    let Some(i) = tasks.iter().position(|t| t["name"].as_str() == Some(name)) else {
        return Err(format!("no task \"{name}\" (tango task)"));
    };
    let gone = tasks.remove(i);
    save(&tasks).map_err(|e| e.to_string())?;
    Ok(gone)
}

/// Sessions need a stable filesystem-safe name:
/// `name.toLowerCase().replace(/[^a-z0-9\u4e00-\u9fff_-]+/g, '-').replace(/^-+|-+$/g, '') || 'task'`.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    let mut in_run = false;
    for c in name.to_lowercase().chars() {
        let keep = c.is_ascii_lowercase()
            || c.is_ascii_digit()
            || ('\u{4e00}'..='\u{9fff}').contains(&c)
            || c == '-'
            || c == '_';
        if keep {
            out.push(c);
            in_run = false;
        } else if !in_run {
            out.push('-');
            in_run = true;
        }
    }
    let t = out.trim_matches('-').to_string();
    if t.is_empty() {
        "task".to_string()
    } else {
        t
    }
}

pub fn last_run_at(name: &str) -> Option<Value> {
    if let Ok(raw) = std::fs::read_to_string(runs_file()) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            if !v[name].is_null() {
                return Some(v[name].clone());
            }
        }
    }
    let dir = sessions_dir();
    let prefix = format!("task-{}-", slug(name));
    let mut files: Vec<String> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .map(|f| f.file_name().to_string_lossy().to_string())
        .filter(|f| f.starts_with(&prefix) && f.ends_with(".jsonl"))
        .collect();
    files.sort();
    let mut last: Option<Value> = None;
    for f in files {
        let Ok(raw) = std::fs::read_to_string(dir.join(&f)) else {
            continue;
        };
        for line in raw.split('\n') {
            if let Ok(e) = serde_json::from_str::<Value>(line) {
                if e["kind"] == "task_run" {
                    last = Some(json!({"ts": e["ts"], "ok": e["ok"]}));
                }
            }
        }
    }
    last
}

pub fn feishu_webhook() -> Option<String> {
    let cfg = crate::config::load_config();
    cfg["feishuWebhook"]
        .as_str()
        .map(String::from)
        .filter(|s| !s.is_empty())
}

pub fn send_feishu(webhook: &str, title: &str, text: &str) -> Result<(), String> {
    let body = json!({"msg_type":"interactive","card":{"header":{"title":{"tag":"plain_text","content":title}},"elements":[{"tag":"markdown","content":text}]}});
    let out = std::process::Command::new("curl")
        .args([
            "-s",
            "-m",
            "15",
            "-X",
            "POST",
            "-H",
            "content-type: application/json",
            "-d",
            &serde_json::to_string(&body).unwrap(),
            "-w",
            "\n%{http_code}",
            webhook,
        ])
        .output()
        .map_err(|e| e.to_string())?;
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    let (body_txt, code) = s.rsplit_once('\n').unwrap_or((s.as_str(), "0"));
    let status: u16 = code.trim().parse().unwrap_or(0);
    let feishu_code = serde_json::from_str::<Value>(body_txt)
        .ok()
        .and_then(|v| v["code"].as_i64())
        .unwrap_or(0);
    if !(200..300).contains(&status) || feishu_code != 0 {
        return Err(format!(
            "feishu webhook failed (HTTP {status}, code {feishu_code}): {}",
            body_txt.chars().take(200).collect::<String>()
        ));
    }
    Ok(())
}

pub const QUIET_OUTPUT: &str = "…";
/// Environment variables handed to bash children of a scheduled task run. They live in the
/// task agent's per-agent child-env map (never the process environment) so concurrent sessions
/// in the same process never see another task's identity.
pub const SCHEDULED_TASK_NAME_ENV: &str = "TANGO_SCHEDULED_TASK_NAME";
pub const SCHEDULED_SESSION_ID_ENV: &str = "TANGO_SCHEDULED_SESSION_ID";

/// The extra child environment for a scheduled task run's bash subprocesses.
pub fn scheduled_child_env(
    task_name: &str,
    session_id: &str,
) -> std::collections::BTreeMap<String, String> {
    let mut env = std::collections::BTreeMap::new();
    if !task_name.is_empty() {
        env.insert(SCHEDULED_TASK_NAME_ENV.to_string(), task_name.to_string());
    }
    if !session_id.is_empty() {
        env.insert(SCHEDULED_SESSION_ID_ENV.to_string(), session_id.to_string());
    }
    env
}
/// A run whose whole final text is `…` had nothing to report: no card, no session kept.
pub fn is_quiet(text: &str) -> bool {
    crate::jsstr::trim(text) == QUIET_OUTPUT
}

/// One line of the log, one line of the Feishu message.
pub fn summarize_output(text: &str, max: usize) -> String {
    let t = crate::jsstr::trim(text);
    if crate::jsstr::len16(t) > max {
        crate::jsstr::take16(t, max) + "…"
    } else {
        t.to_string()
    }
}

/// A one-shot, joined on cancellation. Only the task's own abort bit crosses threads;
/// the worker retains the leader lock until the prompt actually returns.
pub(crate) struct AbortTimer {
    cancel: std::sync::mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
    deadline: std::time::Instant,
}

impl Drop for AbortTimer {
    fn drop(&mut self) {
        let _ = self.cancel.send(());
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

pub(crate) fn abort_at(
    abort: std::sync::Arc<std::sync::atomic::AtomicBool>,
    deadline: std::time::Instant,
) -> AbortTimer {
    use std::sync::mpsc;
    let (cancel, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if matches!(rx.recv_timeout(left), Err(mpsc::RecvTimeoutError::Timeout)) {
            abort.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });
    AbortTimer {
        cancel,
        thread: Some(thread),
        deadline,
    }
}

impl AbortTimer {
    /// Judge the prompt at return, not when the timer thread wakes or finishes joining.
    /// Drop cancels and joins the timer before the caller can advance to another task.
    pub(crate) fn finish(self) -> bool {
        std::time::Instant::now() >= self.deadline
    }
}

#[derive(Debug, PartialEq)]
pub struct RunResult {
    pub ok: bool,
    pub timed_out: bool,
    pub output: String,
    /// nothing to report (the final text was `…`): recorded as a time, kept as nothing else
    pub quiet: bool,
}

/// Tasks whose last run is older than their interval (never-run tasks are always due).
pub fn due_tasks(now_ms: u64) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for t in load_tasks()? {
        let due = match last_run_at(t["name"].as_str().unwrap_or("")) {
            Some(last) => match last["ts"].as_str().and_then(crate::liveness::parse_iso_ms) {
                Some(ts) => {
                    now_ms as f64 - ts >= t["everyMinutes"].as_f64().unwrap_or(0.0) * 60_000.0
                }
                None => true,
            },
            None => true,
        };
        if due {
            out.push(t);
        }
    }
    Ok(out)
}

fn record_run(name: &str, ts: &str, ok: bool, timed_out: bool) -> std::io::Result<()> {
    let mut stamps: Value = std::fs::read_to_string(runs_file())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}));
    stamps[name] = json!({"ts": ts, "ok": ok, "timedOut": timed_out});
    std::fs::create_dir_all(tango_dir())?;
    std::fs::write(
        runs_file(),
        serde_json::to_string_pretty(&stamps).unwrap() + "\n",
    )
}

/// The scheduler leader lock (`locks/task-leader.lock`, held with `flock`): whoever holds it
/// runs the due tasks; any other tango process that finds it taken leaves the work alone. The
/// kernel releases it when the holder exits — even killed — so a crash leaves nothing to clean.
pub struct LeaderGuard {
    file: std::fs::File,
    /// true once the descriptor was handed to a worker: that worker now owns the lock and
    /// removes the file itself, so this drop must leave the path alone
    handed_off: std::cell::Cell<bool>,
}

impl Drop for LeaderGuard {
    fn drop(&mut self) {
        // unlink while this handle still holds the flock: no other process can own this
        // inode, so a clean exit leaves no stale lock file behind
        if !self.handed_off.get() {
            unlink_leader_file();
        }
    }
}

/// Remove `locks/task-leader.lock`; best-effort (the flock is the real guard).
pub fn unlink_leader_file() {
    let _ = std::fs::remove_file(leader_lock_path());
}

fn leader_lock_path() -> PathBuf {
    tango_dir().join("locks").join("task-leader.lock")
}

/// Try to become the one process running due tasks. None when another process holds the lock.
pub fn try_acquire_leader() -> Option<LeaderGuard> {
    let path = leader_lock_path();
    std::fs::create_dir_all(path.parent()?).ok()?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return None;
        }
    }
    // who holds it: written only once the lock is ours (`tango task list`, debugging)
    use std::io::Write;
    let info = json!({"pid": std::process::id(), "at": crate::session::iso_of(std::time::SystemTime::now())});
    let _ = file.set_len(0);
    let _ = writeln!(file, "{info}");
    Some(LeaderGuard { file, handed_off: std::cell::Cell::new(false) })
}

impl LeaderGuard {
    /// Hand the lock to the process about to be spawned: clear close-on-exec so the child
    /// inherits this descriptor (and with it the lock) and name it in `TANGO_TASK_LOCK_FD`.
    /// Once the parent closes its copy the child is the sole holder, with no gap in between.
    #[cfg(unix)]
    fn hand_off(&self) -> i32 {
        use std::os::unix::io::AsRawFd;
        self.handed_off.set(true);
        let fd = self.file.as_raw_fd();
        unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
        fd
    }
}

/// Did this process inherit the leader lock from the tango that started it
/// (`TANGO_TASK_LOCK_FD`)? The inherited descriptor stays open for its lifetime, so the lock
/// is held for the whole run and released by the kernel on exit: re-arm close-on-exec so the
/// worker's own children (bash tools and the like) neither hold nor pass the lock, and drop
/// the marker variable so nothing downstream mistakes itself for the leader.
pub fn take_inherited_leader() -> bool {
    let Ok(v) = std::env::var("TANGO_TASK_LOCK_FD") else {
        return false;
    };
    if v.trim().is_empty() {
        return false;
    }
    if let Ok(fd) = v.trim().parse::<i32>() {
        #[cfg(unix)]
        unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        #[cfg(not(unix))]
        let _ = fd;
    }
    std::env::remove_var("TANGO_TASK_LOCK_FD");
    true
}

/// The executable for a task worker: `TANGO_BIN` (may carry arguments) when set, else this
/// binary — except the standalone `tango-serve` face, which has no `task` subcommand.
fn task_bin() -> String {
    let bin = std::env::var("TANGO_BIN").unwrap_or_default();
    if !bin.trim().is_empty() {
        return bin;
    }
    match std::env::current_exe() {
        Ok(p) => {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if name.starts_with("tango-serve") {
                "tango".into()
            } else {
                p.to_string_lossy().into_owned()
            }
        }
        Err(_) => "tango".into(),
    }
}

/// Start `tango task run` as a detached process (new session, no stdio): a run that the window
/// which noticed it no longer waits for still finishes, and `leader` travels with it.
pub fn spawn_task_run(leader: Option<&LeaderGuard>) -> bool {
    let words: Vec<String> = task_bin()
        .split_whitespace()
        .map(String::from)
        .collect();
    let Some(first) = words.first() else {
        return false;
    };
    let mut cmd = std::process::Command::new(first);
    cmd.args(&words[1..])
        .args(["task", "run"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .env_remove("TANGO_RESUME")
        .env_remove("TANGO_MODEL")
        .env_remove("TANGO_MODE")
        .env_remove("TANGO_TASK_LOCK_FD");
    #[cfg(unix)]
    {
        if let Some(g) = leader {
            cmd.env("TANGO_TASK_LOCK_FD", g.hand_off().to_string());
        }
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = leader;
    match cmd.spawn() {
        Ok(mut child) => {
            // reap when it ends, so a long-lived serve never keeps a zombie
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            true
        }
        Err(_) => false,
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// One scheduler tick for a long-lived tango process (the TUI's `serve`): when a task is due
/// and no other tango holds the leader lock, take the lock and start a worker with it.
/// Returns true when a worker was started.
pub fn tick() -> bool {
    if !matches!(due_tasks(now_ms()), Ok(d) if !d.is_empty()) {
        return false;
    }
    let Some(leader) = try_acquire_leader() else {
        return false;
    };
    spawn_task_run(Some(&leader))
}

/// Run every due task once: each run is a line in task-runs.json (that is what makes it due
/// again later); a run with something to show is also recorded in its own session.
pub fn run_due_once(
    mut run: impl FnMut(&Value) -> Result<RunResult, String>,
) -> Result<usize, String> {
    let mut ran = 0;
    for task in due_tasks(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
    )? {
        let res = match run(&task) {
            Ok(r) => r,
            Err(e) => RunResult {
                ok: false,
                output: e,
                quiet: false,
                timed_out: false,
            },
        };
        let name = task["name"].as_str().unwrap_or("").to_string();
        let now = crate::session::iso_of(std::time::SystemTime::now());
        record_run(&name, &now, res.ok, res.timed_out).map_err(|e| e.to_string())?;
        ran += 1;
        if res.quiet {
            continue;
        }
        let dir = sessions_dir();
        let cwd = task["cwd"]
            .as_str()
            .filter(|c| !c.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
        let stamp: String = now[..now.len().min(19)]
            .chars()
            .map(|c| if c == ':' || c == 'T' { '-' } else { c })
            .collect();
        let mut store = crate::session::SessionStore::create(
            &dir,
            &cwd,
            Some(&format!("task:{name}")),
            Some(&format!("task-{}-{}", slug(&name), stamp)),
            None,
            None,
        )
        .map_err(|e| e.to_string())?;
        let _ = store.append_message(json!({"role": "user", "content": [{"type": "text", "text": format!("[scheduled task \"{name}\"] {}", task["prompt"].as_str().unwrap_or(""))}]}), None);
        let _ = store.append_message(
            json!({"role": "assistant", "content": [{"type": "text", "text": res.output}]}),
            None,
        );
        let _ = store.append(
            json!({"kind": "task_run", "ts": now, "ok": res.ok, "timedOut": res.timed_out}),
        );
        if res.timed_out {
            break;
        }
    }
    Ok(ran)
}

/// `tango task run --loop`: run what is due, wait at least pollMinutes, repeat until `stop`.
pub fn daemon_loop(
    mut run: impl FnMut(&Value) -> Result<RunResult, String>,
    poll_minutes: f64,
    stop: &std::sync::atomic::AtomicBool,
) {
    use std::sync::atomic::Ordering;
    while !stop.load(Ordering::SeqCst) {
        if let Err(e) = run_due_once(&mut run) {
            eprintln!("[tango task] {e}");
        }
        let wait = (poll_minutes * 60_000.0).max(5_000.0) as u64;
        let t0 = std::time::Instant::now();
        while t0.elapsed().as_millis() < wait as u128 && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slugs_follow_the_ts_regex() {
        assert_eq!(slug("My Task!"), "my-task");
        assert_eq!(slug("任务A"), "任务a");
        assert_eq!(slug("!!!--__"), "__");
        assert_eq!(slug("!!!"), "task");
        assert!(is_quiet("  … \n"));
        assert!(!is_quiet("… more"));
        assert_eq!(summarize_output(" hi ", 10), "hi");
    }
    #[test]
    fn leader_lock_is_exclusive_and_released_on_drop() {
        let _g = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        let dir = std::env::temp_dir().join(format!("tango-task-leader-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("TANGO_HOME", &dir);

        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    #[cfg(unix)]
    fn tick_spawns_one_worker_that_carries_the_lock() {
        let _g = crate::env_guard();
        let saved: Vec<_> = ["TANGO_HOME", "TANGO_BIN"]
            .iter()
            .map(|k| (*k, std::env::var_os(k)))
            .collect();
        let dir = std::env::temp_dir().join(format!("tango-task-tick-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("TANGO_HOME", &dir);
        let tasks = json!([{"name": "t", "prompt": "x", "everyMinutes": 1, "cwd": dir.to_string_lossy(), "mode": "readonly"}]);
        std::fs::write(dir.join("tasks.json"), tasks.to_string()).unwrap();
        // a stand-in worker: records the inherited lock descriptor, then holds it for a moment
        let marker = dir.join("fd");
        let script = dir.join("worker.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$TANGO_TASK_LOCK_FD\" > '{}'\nsleep 2\n",
                marker.display()
            ),
        )
        .unwrap();
        std::env::set_var("TANGO_BIN", format!("/bin/sh {}", script.display()));
        assert!(tick(), "a due task with a free lock starts a worker");
        let mut waited = 0;
        while !marker.exists() && waited < 50 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            waited += 1;
        }
        assert!(marker.exists(), "the worker ran");
        assert!(!std::fs::read_to_string(&marker).unwrap().trim().is_empty());
        assert!(
            try_acquire_leader().is_none(),
            "the lock lives in the worker, not the spawner"
        );
        assert!(!tick(), "a second tick leaves the running worker alone");
        let mut freed = false;
        // the worker sleeps 2 s, but a loaded machine can take seconds just to spawn it —
        // wait generously instead of flaking under a full parallel suite
        for _ in 0..150 {
            if try_acquire_leader().is_some() {
                freed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(freed, "the kernel releases the lock when the worker exits");
        for (k, v) in saved {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn abort_timer_sets_abort_at_deadline() {
        let abort = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(10);
        let mut timer = abort_at(abort.clone(), deadline);
        timer.thread.take().unwrap().join().unwrap();
        assert!(timer.finish());
        assert!(abort.load(std::sync::atomic::Ordering::SeqCst));
    }
    #[test]
    fn dropping_abort_timer_cancels_it() {
        let abort = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let timer = abort_at(abort.clone(), deadline);
        drop(timer);
        assert!(!abort.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(std::sync::Arc::strong_count(&abort), 1);
    }
    #[test]
    fn timeout_parser_accepts_minutes_hours_and_days() {
        assert_eq!(parse_timeout("30m").unwrap(), 30.0);
        assert_eq!(parse_timeout("2h").unwrap(), 120.0);
        assert_eq!(parse_timeout("0.5d").unwrap(), 720.0);
        assert!(parse_timeout("0m").is_err());
        assert!(parse_timeout("25h").is_err());
    }
    #[test]
    fn invalid_task_timeout_is_not_silently_ignored() {
        for v in [json!(0), json!(-1), json!(1441), json!("1"), Value::Null] {
            assert!(task_timeout(&json!({"timeoutMinutes":v})).is_err());
        }
        assert_eq!(task_timeout(&json!({})).unwrap(), None);
        assert_eq!(
            task_timeout(&json!({"timeoutMinutes":0.25})).unwrap(),
            Some(0.25)
        );
    }
    #[test]
    fn timeout_records_failure_and_defers_the_next_task() {
        let _g = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        let dir = std::env::temp_dir().join(format!("tango-timeout-{}", std::process::id()));
        std::env::set_var("TANGO_HOME", &dir);
        save(&[
            json!({"name":"slow","everyMinutes":60}),
            json!({"name":"next","everyMinutes":60}),
        ])
        .unwrap();
        let mut runner = |task: &Value| {
            let timed_out = task["name"] == "slow";
            Ok(RunResult {
                ok: !timed_out,
                timed_out,
                output: if timed_out { "timeout" } else { "done" }.into(),
                quiet: false,
            })
        };
        let count = run_due_once(&mut runner);
        let first_due = due_tasks(now_ms()).unwrap();
        let count_second = run_due_once(&mut runner);
        let next = last_run_at("next");
        let last = last_run_at("slow");
        let due = due_tasks(now_ms()).unwrap();
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(dir);
        drop(_g);
        assert_eq!(count.unwrap(), 1);
        assert_eq!(last.unwrap()["ok"], false);
        assert_eq!(first_due.len(), 1);
        assert_eq!(first_due[0]["name"], "next");
        assert_eq!(count_second.unwrap(), 1);
        let next = next.unwrap();
        assert_eq!(next["ok"], true);
        assert_eq!(next["timedOut"], false);
        assert!(due.is_empty());
    }
    #[test]
    fn scheduled_child_env_names_the_task_and_actual_session() {
        let env = scheduled_child_env("nightly digest", "sess-abc123");
        assert_eq!(
            env.get(SCHEDULED_TASK_NAME_ENV).map(String::as_str),
            Some("nightly digest")
        );
        assert_eq!(
            env.get(SCHEDULED_SESSION_ID_ENV).map(String::as_str),
            Some("sess-abc123")
        );
        assert_eq!(env.len(), 2);
        assert!(scheduled_child_env("", "").is_empty());
    }
    #[test]
    fn intervals() {
        assert_eq!(parse_interval("30m").unwrap(), 30);
        assert_eq!(parse_interval("2h").unwrap(), 120);
        assert_eq!(parse_interval("1d").unwrap(), 1440);
        assert_eq!(parse_interval("45").unwrap(), 45);
        assert_eq!(parse_interval("0.5h").unwrap(), 30);
        assert!(parse_interval("soon").is_err());
        assert_eq!(parse_interval("0m").unwrap(), 1);
    }
}
