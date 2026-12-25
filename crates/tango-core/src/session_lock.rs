//! Port of src/core/session-lock.ts: per-session liveness files under <tango>/locks/sessions/.
use crate::liveness::{is_same_process, process_starts, still_holds};
use serde_json::{json, Value};
use std::path::PathBuf;

fn lock_root() -> PathBuf {
    crate::paths::tango_dir().join("locks")
}
fn lock_dir() -> PathBuf {
    lock_root().join("sessions")
}
fn lock_file(id: &str) -> PathBuf {
    lock_dir().join(format!("{id}.json"))
}

fn read_json(p: &std::path::Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

fn pid_of(v: &Value) -> Option<u32> {
    let p = v["pid"].as_f64()?;
    (p > 1.0 && p.fract() == 0.0 && p <= u32::MAX as f64).then_some(p as u32)
}

/// Mark `session_id` as open by this process. The caller removes it on exit via `release_session_lock`.
pub fn hold_session_lock(session_id: &str, cwd: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(lock_dir())?;
    let lock = json!({ "pid": std::process::id(), "cwd": cwd, "at": crate::session::iso_of(std::time::SystemTime::now()) });
    std::fs::write(lock_file(session_id), serde_json::to_string(&lock).unwrap())
}

/// Exit-time cleanup: unlink only while the file is still ours.
pub fn release_session_lock(session_id: &str) {
    let f = lock_file(session_id);
    if read_json(&f).and_then(|v| pid_of(&v)) == Some(std::process::id()) {
        let _ = std::fs::remove_file(f);
    }
}

/// The live process (other than this one) holding `session_id`, or None.
pub fn session_holder(session_id: &str) -> Option<Value> {
    let lock = read_json(&lock_file(session_id))?;
    let pid = pid_of(&lock)?;
    if pid == std::process::id() {
        return None;
    }
    is_same_process(
        pid,
        lock["at"].as_str(),
        process_starts(&[pid]).get(&pid).copied(),
    )
    .then_some(lock)
}

fn json_files(dir: &std::path::Path) -> Option<Vec<String>> {
    let rd = std::fs::read_dir(dir).ok()?;
    Some(
        rd.filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|f| f.ends_with(".json"))
            .collect(),
    )
}

/// Every session a live process holds open (this one included), as (sessionId, lock).
pub fn live_session_locks() -> Vec<(String, Value)> {
    let Some(files) = json_files(&lock_dir()) else {
        return vec![];
    };
    let mut found: Vec<(String, Value, u32)> = Vec::new();
    for f in files {
        if let Some(lock) = read_json(&lock_dir().join(&f)) {
            if let Some(pid) = pid_of(&lock) {
                found.push((f[..f.len() - 5].to_string(), lock, pid));
            }
        }
    }
    let starts = process_starts(&found.iter().map(|x| x.2).collect::<Vec<_>>());
    found
        .into_iter()
        .filter(|(_, l, pid)| is_same_process(*pid, l["at"].as_str(), starts.get(pid).copied()))
        .map(|(s, l, _)| (s, l))
        .collect()
}

/// Lock files whose process died or whose pid was recycled — the orphan locks the cleanup
/// panel lists and removes: `(id-or-name, bytes)` per file, both lock directories included.
pub fn stale_locks() -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = Vec::new();
    for dir in [lock_root(), lock_dir()] {
        let Some(files) = json_files(&dir) else {
            continue;
        };
        let mut locks: Vec<(PathBuf, String, u32, Option<String>)> = Vec::new();
        for f in files {
            let p = dir.join(&f);
            if let Some(v) = read_json(&p) {
                if let Some(pid) = pid_of(&v) {
                    locks.push((p, f, pid, v["at"].as_str().map(String::from)));
                }
            }
        }
        let starts = process_starts(&locks.iter().map(|l| l.2).collect::<Vec<_>>());
        for (file, name, pid, at) in locks {
            if is_same_process(pid, at.as_deref(), starts.get(&pid).copied()) {
                continue;
            }
            // the same double check clean_stale_locks does: re-read and require still_holds false
            let Some(again) = read_json(&file) else { continue };
            let stale = match pid_of(&again) {
                Some(p) => !still_holds(p, again["at"].as_str()),
                None => false,
            };
            if stale {
                let bytes = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
                out.push((name, bytes));
            }
        }
    }
    out
}

/// Remove lock files whose process died or whose pid was recycled. Returns how many went.
pub fn clean_stale_locks() -> usize {
    let mut removed = 0;
    for dir in [lock_root(), lock_dir()] {
        let Some(files) = json_files(&dir) else {
            continue;
        };
        let mut locks: Vec<(PathBuf, u32, Option<String>)> = Vec::new();
        for f in files {
            let p = dir.join(&f);
            if let Some(v) = read_json(&p) {
                if let Some(pid) = v["pid"]
                    .as_f64()
                    .filter(|_| v["pid"].is_number())
                    .and_then(|_| pid_of(&v))
                {
                    locks.push((p, pid, v["at"].as_str().map(String::from)));
                }
            }
        }
        let starts = process_starts(&locks.iter().map(|l| l.1).collect::<Vec<_>>());
        for (file, pid, at) in locks {
            if is_same_process(pid, at.as_deref(), starts.get(&pid).copied()) {
                continue;
            }
            let Some(again) = read_json(&file) else {
                continue;
            };
            match pid_of(&again) {
                Some(p) if !still_holds(p, again["at"].as_str()) => {}
                _ => continue,
            }
            if std::fs::remove_file(&file).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}
