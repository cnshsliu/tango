//! `tango restart`: ask running TUI sessions to restart themselves on the binary on PATH —
//! the same as typing `/restart` in each, but from one place (a shell, a script, another
//! session). A request is an empty-handed file named for the session, under the tango home;
//! each TUI looks for its own on its idle tick and restarts when no turn is running, so a
//! session in the middle of work is not cut off — it restarts once the turn ends.
//!
//! Only a TUI that already has this code can honor a request: a session started before it
//! cannot be told to restart this way.
use crate::paths::tango_dir;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub fn dir() -> PathBuf {
    tango_dir().join("restart")
}

fn file(dir: &Path, id: &str) -> PathBuf {
    dir.join(id)
}

/// How long a request stays valid. A request is meant for the sessions running now; one left
/// behind by a session that quit must not restart it when it is resumed hours later.
pub const FRESH_MS: u64 = 5 * 60_000;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Ask each of `ids` to restart. Returns how many requests were written.
pub fn request(ids: &[String]) -> std::io::Result<usize> {
    let d = dir();
    std::fs::create_dir_all(&d)?;
    let at = now_ms();
    for id in ids {
        std::fs::write(file(&d, id), json!({"at": at}).to_string())?;
    }
    Ok(ids.len())
}

/// Whether this session has a request waiting. An expired one is removed and reads as none.
pub fn requested(id: &str) -> bool {
    let d = dir();
    fresh_at(&d, id, now_ms()).is_some()
}

/// The request is taken: remove it, so one ask restarts the session once.
pub fn clear(id: &str) {
    let _ = std::fs::remove_file(file(&dir(), id));
}

fn fresh_at(d: &Path, id: &str, now: u64) -> Option<Value> {
    let p = file(d, id);
    let raw = std::fs::read_to_string(&p).ok()?;
    let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    let at = v["at"].as_u64().unwrap_or(0);
    // a request written by hand (no body) still counts while its file is new
    let at = if at == 0 {
        let mtime = std::fs::metadata(&p).ok()?.modified().ok()?;
        mtime.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64
    } else {
        at
    };
    if now.saturating_sub(at) > FRESH_MS {
        let _ = std::fs::remove_file(&p);
        return None;
    }
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(tag: &str) -> PathBuf {
        let h = std::env::temp_dir().join(format!("tango-restart-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&h);
        std::fs::create_dir_all(&h).unwrap();
        h
    }

    #[test]
    fn a_request_is_written_read_and_taken_once() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let h = home("one");
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &h);
        assert!(!requested("abc"), "nothing asked yet");
        assert_eq!(request(&["abc".into(), "def".into()]).unwrap(), 2);
        assert!(requested("abc") && requested("def"));
        clear("abc");
        assert!(!requested("abc"), "taken: one ask, one restart");
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn an_expired_request_is_ignored_and_removed() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let h = home("stale");
        let d = h.join("restart");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("old"), json!({"at": 1_000_u64}).to_string()).unwrap();
        assert!(fresh_at(&d, "old", 1_000 + FRESH_MS + 1).is_none(), "a resume hours later must not restart");
        assert!(!d.join("old").exists(), "the stale file is removed");
        // a hand-written request (no body) counts by its mtime
        std::fs::write(d.join("byhand"), "").unwrap();
        assert!(fresh_at(&d, "byhand", now_ms()).is_some());
        let _ = std::fs::remove_dir_all(&h);
    }
}
