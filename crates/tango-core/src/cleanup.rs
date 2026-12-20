//! Storage hygiene: the dry-run plan and the executor behind the `/storage` panel and
//! `tango sessions cleanup`. Five buckets, each removable on its own:
//!
//! - `empty` — session files nothing was ever said in (no content lines, older than 10 min,
//!   not the current session, no live lock) — the same rule `SessionStore::sweep_empty` uses;
//! - `trash` — recycle-bin files past `trashRetentionDays` (see `session_index::purge_expired`);
//! - `snapshots` — git snapshots whose session no longer exists (neither in the sessions
//!   directory nor in the recycle bin);
//! - `locks` — lock files of dead or recycled pids (`session_lock::clean_stale_locks`);
//! - `goals` — goal files whose session no longer exists.
//!
//! `plan` only reads. `apply` re-checks each candidate right before deleting it, so a session
//! that became live or got content between the two is left alone.

use crate::paths::tango_dir;
use crate::session::file_holds_content;
use crate::session_index as sidx;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// How young an empty session must be to be left alone (a start that was never prompted
/// may still be about to be).
pub const EMPTY_KEEP_AGE_MS: u64 = 10 * 60_000;
pub const CATEGORIES: [&str; 5] = ["empty", "trash", "snapshots", "locks", "goals"];
const ITEMS_SHOWN: usize = 20;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn snapshots_dir() -> PathBuf {
    tango_dir().join("snapshots")
}

fn goals_dir() -> PathBuf {
    tango_dir().join("goal")
}

fn lock_file_for(id: &str) -> PathBuf {
    tango_dir()
        .join("locks")
        .join("sessions")
        .join(format!("{id}.json"))
}

fn live_ids() -> HashSet<String> {
    crate::session_lock::live_session_locks()
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn session_ids(dir: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for f in rd.flatten() {
            let name = f.file_name().to_string_lossy().to_string();
            if let Some(id) = name.strip_suffix(".jsonl") {
                out.insert(id.to_string());
            }
        }
    }
    out
}

/// Session files that hold nothing and are old enough to go.
pub fn empty_sessions(dir: &Path, current: Option<&str>, now: i64) -> Vec<Value> {
    let live = live_ids();
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for f in rd.flatten() {
        let name = f.file_name().to_string_lossy().to_string();
        let Some(id) = name.strip_suffix(".jsonl") else {
            continue;
        };
        if current == Some(id) || live.contains(id) {
            continue;
        }
        let Ok(md) = f.metadata() else { continue };
        let mtime = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        if now - mtime < EMPTY_KEEP_AGE_MS as i64 {
            continue;
        }
        if file_holds_content(&f.path()) {
            continue;
        }
        out.push(json!({"id": id, "bytes": md.len(), "ageMinutes": (now - mtime) / 60_000}));
    }
    out
}

/// Snapshots whose session file is gone (not in the sessions directory, not in the trash,
/// and not the open one).
pub fn orphan_snapshots(dir: &Path, current: Option<&str>) -> Vec<Value> {
    let sessions = session_ids(dir);
    let trashed = session_ids(&sidx::trash_dir(dir));
    crate::git_snapshot::snapshot_inventory(&snapshots_dir())
        .into_iter()
        .filter(|s| {
            current != Some(s.id.as_str())
                && !sessions.contains(&s.id)
                && !trashed.contains(&s.id)
        })
        .map(|s| json!({"id": s.id, "bytes": s.bytes, "files": s.files}))
        .collect()
}

/// Lock files whose process is gone.
pub fn orphan_locks() -> Vec<Value> {
    crate::session_lock::stale_locks()
        .into_iter()
        .map(|(name, bytes)| json!({"id": name.trim_end_matches(".json"), "bytes": bytes}))
        .collect()
}

/// Goal files whose session file is gone (not in the sessions directory, not in the trash).
pub fn orphan_goals(dir: &Path, current: Option<&str>) -> Vec<Value> {
    let sessions = session_ids(dir);
    let trashed = session_ids(&sidx::trash_dir(dir));
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(goals_dir()) else {
        return out;
    };
    for f in rd.flatten() {
        let name = f.file_name().to_string_lossy().to_string();
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        if current == Some(id) || sessions.contains(id) || trashed.contains(id) {
            continue;
        }
        let bytes = f.metadata().map(|m| m.len()).unwrap_or(0);
        out.push(json!({"id": id, "bytes": bytes}));
    }
    out
}

fn items_of(dir: &Path, category: &str, current: Option<&str>, now: i64) -> Vec<Value> {
    match category {
        "empty" => empty_sessions(dir, current, now),
        "trash" => {
            let days = sidx::trash_retention_days();
            sidx::trash_expired(dir, now, days)
        }
        "snapshots" => orphan_snapshots(dir, current),
        "locks" => orphan_locks(),
        "goals" => orphan_goals(dir, current),
        _ => Vec::new(),
    }
}

fn bucket(dir: &Path, category: &str, current: Option<&str>, now: i64) -> Value {
    let items = items_of(dir, category, current, now);
    let bytes: u64 = items.iter().filter_map(|i| i["bytes"].as_u64()).sum();
    let count = items.len();
    let shown: Vec<Value> = items.into_iter().take(ITEMS_SHOWN).collect();
    json!({"id": category, "count": count, "bytes": bytes, "items": shown})
}

/// The dry-run: every bucket's count, bytes and (up to 20) items.
pub fn plan(dir: &Path, current: Option<&str>, now: i64) -> Value {
    let cats: Vec<Value> = CATEGORIES
        .iter()
        .map(|c| bucket(dir, c, current, now))
        .collect();
    let count: u64 = cats.iter().map(|c| c["count"].as_u64().unwrap_or(0)).sum();
    let bytes: u64 = cats.iter().map(|c| c["bytes"].as_u64().unwrap_or(0)).sum();
    json!({"categories": cats, "count": count, "bytes": bytes,
           "trashRetentionDays": sidx::trash_retention_days()})
}

/// Delete what `categories` name (`"all"` expands to every bucket), re-checking each candidate
/// right before removing it. Returns which buckets were cleaned, how many and how much.
pub fn apply(dir: &Path, current: Option<&str>, categories: &[String], now: i64) -> Value {
    let mut cats: Vec<String> = Vec::new();
    for c in categories {
        if c == "all" {
            cats.extend(CATEGORIES.iter().map(|s| s.to_string()));
        } else if CATEGORIES.contains(&c.as_str()) {
            cats.push(c.clone());
        }
    }
    cats.sort();
    cats.dedup();
    let mut removed: serde_json::Map<String, Value> = serde_json::Map::new();
    let mut count = 0u64;
    let mut bytes = 0u64;
    for c in &cats {
        let (n, b) = match c.as_str() {
            "empty" => {
                let mut n = 0u64;
                let mut b = 0u64;
                for item in empty_sessions(dir, current, now) {
                    let Some(id) = item["id"].as_str() else { continue };
                    let path = dir.join(format!("{id}.jsonl"));
                    if std::fs::remove_file(&path).is_ok() {
                        n += 1;
                        b += item["bytes"].as_u64().unwrap_or(0);
                    }
                }
                (n, b)
            }
            "trash" => {
                let (n, b) = sidx::purge_expired_at(dir, now, sidx::trash_retention_days());
                (n as u64, b)
            }
            "snapshots" => {
                let mut n = 0u64;
                let mut b = 0u64;
                for item in orphan_snapshots(dir, current) {
                    let Some(id) = item["id"].as_str() else { continue };
                    let path = snapshots_dir().join(id);
                    if std::fs::remove_dir_all(&path).is_ok() {
                        n += 1;
                        b += item["bytes"].as_u64().unwrap_or(0);
                    }
                }
                (n, b)
            }
            "locks" => {
                let b: u64 = orphan_locks().iter().filter_map(|i| i["bytes"].as_u64()).sum();
                (crate::session_lock::clean_stale_locks() as u64, b)
            }
            "goals" => {
                let mut n = 0u64;
                let mut b = 0u64;
                for item in orphan_goals(dir, current) {
                    let Some(id) = item["id"].as_str() else { continue };
                    let path = goals_dir().join(format!("{id}.json"));
                    if std::fs::remove_file(&path).is_ok() {
                        n += 1;
                        b += item["bytes"].as_u64().unwrap_or(0);
                    }
                }
                (n, b)
            }
            _ => (0, 0),
        };
        removed.insert(c.clone(), json!({"count": n, "bytes": b}));
        count += n;
        bytes += b;
    }
    json!({"removed": Value::Object(removed), "count": count, "bytes": bytes})
}

/// The lock file path of a session, for tests and documents that name it.
pub fn lock_path(id: &str) -> PathBuf {
    lock_file_for(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionStore;
    use serde_json::json;
    use std::time::Duration;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tango-clean-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sessions")).unwrap();
        std::fs::create_dir_all(d.join("snapshots")).unwrap();
        std::fs::create_dir_all(d.join("goal")).unwrap();
        std::fs::create_dir_all(d.join("locks").join("sessions")).unwrap();
        d
    }

    fn age(path: &Path, mins: u64) {
        let t = SystemTime::now() - Duration::from_secs(mins * 60);
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(t).unwrap();
    }

    fn write_session(path: &Path, id: &str, with_message: bool) {
        let mut s = format!(
            "{}\n",
            json!({"kind":"meta","id":id,"createdAt":"2026-01-01T00:00:00Z","cwd":"/w"})
        );
        if with_message {
            s += &(json!({"kind":"message","ts":"2026-01-01T00:00:01Z","message":{"role":"user","content":[{"type":"text","text":"x"}]}}).to_string() + "\n");
        }
        std::fs::write(path, s).unwrap();
    }

    #[test]
    fn plan_finds_each_bucket_and_apply_removes_only_those() {
        let home = tmp("all");
        let sessions = home.join("sessions");
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &home);

        // empty: an old empty file (goes), a fresh empty one (kept), a file with content (kept)
        write_session(&sessions.join("empty-old.jsonl"), "empty-old", false);
        age(&sessions.join("empty-old.jsonl"), 30);
        write_session(&sessions.join("empty-new.jsonl"), "empty-new", false);
        write_session(&sessions.join("has-msg.jsonl"), "has-msg", true);

        // trash: an expired entry
        write_session(&sessions.join("trashed-old.jsonl"), "trashed-old", true);
        sidx::trash(&sessions, &["trashed-old".to_string()]).unwrap();
        let mut ops = sidx::trash_ops(&sessions);
        ops[0]["at"] = json!("2026-01-01T00:00:00Z");
        std::fs::write(
            sidx::trash_dir(&sessions).join("manifest.json"),
            json!({"version": 1, "ops": ops}).to_string(),
        )
        .unwrap();

        // snapshots: one for a gone session (orphan), one for a live session file
        std::fs::create_dir_all(home.join("snapshots").join("gone-session")).unwrap();
        std::fs::write(home.join("snapshots").join("gone-session").join("s0"), "abc").unwrap();
        std::fs::create_dir_all(home.join("snapshots").join("has-msg")).unwrap();
        std::fs::write(home.join("snapshots").join("has-msg").join("s0"), "abc").unwrap();

        // locks: one for a pid that cannot be alive (dead), one for a session file that exists
        std::fs::write(
            home.join("locks").join("sessions").join("dead.json"),
            json!({"pid": 999999u32, "at": "2020-01-01T00:00:00Z"}).to_string(),
        )
        .unwrap();

        // goals: orphan + a live one
        std::fs::write(home.join("goal").join("gone-goal.json"), "{\"text\":\"x\"}").unwrap();
        std::fs::write(home.join("goal").join("has-msg.json"), "{\"text\":\"y\"}").unwrap();

        let p = plan(&sessions, None, now_ms());
        let get = |id: &str| {
            p["categories"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["id"] == id)
                .unwrap()
                .clone()
        };
        assert_eq!(get("empty")["count"], 1);
        assert_eq!(get("empty")["items"][0]["id"], "empty-old");
        assert_eq!(get("trash")["count"], 1);
        assert_eq!(get("snapshots")["count"], 1);
        assert_eq!(get("snapshots")["items"][0]["id"], "gone-session");
        assert_eq!(get("locks")["count"], 1);
        assert_eq!(get("locks")["items"][0]["id"], "dead");
        assert_eq!(get("goals")["count"], 1);
        assert_eq!(get("goals")["items"][0]["id"], "gone-goal");
        assert_eq!(p["count"], 5);

        // planning changed nothing
        assert!(sessions.join("empty-old.jsonl").exists());
        assert!(sidx::trash_dir(&sessions).join("trashed-old.jsonl").exists());

        // clean two buckets only
        let r = apply(&sessions, None, &["empty".into(), "snapshots".into()], now_ms());
        assert_eq!(r["removed"]["empty"]["count"], 1);
        assert_eq!(r["removed"]["snapshots"]["count"], 1);
        assert!(!sessions.join("empty-old.jsonl").exists());
        assert!(sessions.join("empty-new.jsonl").exists(), "too fresh to touch");
        assert!(sessions.join("has-msg.jsonl").exists());
        assert!(!home.join("snapshots").join("gone-session").exists());
        assert!(home.join("snapshots").join("has-msg").exists(), "its session exists");
        assert!(sidx::trash_dir(&sessions).join("trashed-old.jsonl").exists());
        assert!(home.join("goal").join("gone-goal.json").exists());

        // then the rest
        let r = apply(&sessions, None, &["all".into()], now_ms());
        assert_eq!(r["removed"]["trash"]["count"], 1);
        assert_eq!(r["removed"]["locks"]["count"], 1);
        assert_eq!(r["removed"]["goals"]["count"], 1);
        assert!(!sidx::trash_dir(&sessions).join("trashed-old.jsonl").exists());
        assert!(!home.join("locks").join("sessions").join("dead.json").exists());
        assert!(!home.join("goal").join("gone-goal.json").exists());
        assert!(home.join("goal").join("has-msg.json").exists());
        let after = plan(&sessions, None, now_ms());
        assert_eq!(after["count"], 0, "{after}");

        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_trashed_session_keeps_its_snapshot_and_goal() {
        let home = tmp("trashkeep");
        let sessions = home.join("sessions");
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &home);
        write_session(&sessions.join("s1.jsonl"), "s1", true);
        std::fs::create_dir_all(home.join("snapshots").join("s1")).unwrap();
        std::fs::write(home.join("goal").join("s1.json"), "{}").unwrap();
        sidx::trash(&sessions, &["s1".to_string()]).unwrap();
        let p = plan(&sessions, None, now_ms());
        let count = |id: &str| {
            p["categories"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["id"] == id)
                .unwrap()["count"]
                .as_u64()
                .unwrap()
        };
        assert_eq!(count("snapshots"), 0, "in the recycle bin: still restorable");
        assert_eq!(count("goals"), 0);
        // the open session is never counted even if its file is empty and old
        write_session(&sessions.join("cur.jsonl"), "cur", false);
        age(&sessions.join("cur.jsonl"), 60);
        let p = plan(&sessions, Some("cur"), now_ms());
        let empty = p["categories"].as_array().unwrap().iter().find(|c| c["id"] == "empty").unwrap();
        assert_eq!(empty["count"], 0);
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}
