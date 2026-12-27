//! Lightweight Swarm summary for the main chat status bar.
//!
//! TUI stays independent of the Swarm Runtime crate: it only reads the local
//! runtime metadata file to avoid auto-starting a daemon, then asks the sibling
//! `tango-swarm-runtime` CLI for `swarm list --json` at a throttled interval.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

static CACHE: Mutex<Option<(Instant, String)>> = Mutex::new(None);
const REFRESH: Duration = Duration::from_secs(15);

pub fn format_summary(value: &Value) -> Option<String> {
    let swarms = value.get("swarms")?.as_array()?;
    let active: Vec<&Value> = swarms
        .iter()
        .filter(|swarm| {
            !matches!(
                swarm["state"].as_str(),
                Some("completed" | "cancelled" | "failed")
            )
        })
        .collect();
    if active.is_empty() {
        return None;
    }
    let mut running = 0usize;
    let mut waiting = 0usize;
    let blocked = 0usize;
    let mut goals = Vec::new();
    for swarm in &active {
        match swarm["state"].as_str().unwrap_or("") {
            "running" | "created" => running += 1,
            _ => waiting += 1,
        }
        if let Some(goal) = swarm["goal"].as_str() {
            goals.push(goal.chars().take(24).collect::<String>());
        }
    }
    let first = goals.first().map(String::as_str).unwrap_or("swarm");
    let mut text = format!(" swarm {running}▶");
    if waiting > 0 {
        text.push_str(&format!(" {waiting}⏸"));
    }
    if blocked > 0 {
        text.push_str(&format!(" {blocked}!"));
    }
    text.push_str(&format!(" · {first} "));
    Some(text)
}

fn swarm_root() -> PathBuf {
    if let Ok(path) = std::env::var("TANGO_SWARM_HOME") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    let home = std::env::var("TANGO_HOME").unwrap_or_else(|_| {
        #[cfg(windows)]
        {
            let profile = std::env::var("USERPROFILE").unwrap_or_default();
            format!("{profile}\\.tango")
        }
        #[cfg(not(windows))]
        {
            let home = std::env::var("HOME").unwrap_or_default();
            format!("{home}/.tango")
        }
    });
    PathBuf::from(home).join("swarm")
}

fn runtime_binary() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let name = if cfg!(windows) {
                "tango-swarm-runtime.exe"
            } else {
                "tango-swarm-runtime"
            };
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    which("tango-swarm-runtime")
}

fn which(program: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let candidate = dir.join(format!("{program}.exe"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn load_now() -> String {
    let root = swarm_root();
    // Only query when a Runtime is already running/configured; never auto-start one from the TUI.
    if !root.join("runtime.json").exists() && !root.join("auth.token").exists() {
        return String::new();
    }
    let Some(binary) = runtime_binary() else {
        return String::new();
    };
    let output = match std::process::Command::new(binary)
        .args(["swarm", "list", "--json", "--root"])
        .arg(&root)
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return String::new(),
    };
    let value: Value = match serde_json::from_slice(&output.stdout) {
        Ok(value) => value,
        Err(_) => return String::new(),
    };
    format_summary(&value).unwrap_or_default()
}

pub fn cached_summary() -> String {
    if cfg!(test) {
        return String::new();
    }
    let Ok(mut cache) = CACHE.lock() else {
        return String::new();
    };
    if let Some((at, text)) = cache.as_ref() {
        if at.elapsed() < REFRESH {
            return text.clone();
        }
    }
    let text = load_now();
    *cache = Some((Instant::now(), text.clone()));
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn formats_active_swarm_status_and_hides_terminal_swarms() {
        let value = json!({
            "swarms": [
                {"goal": "deliver feature", "state": "running"},
                {"goal": "paused work", "state": "paused"},
                {"goal": "done", "state": "completed"}
            ]
        });
        let text = format_summary(&value).unwrap();
        assert!(text.contains("1▶"), "{text}");
        assert!(text.contains("1⏸"), "{text}");
        assert!(text.contains("deliver feature"), "{text}");
        assert!(!text.contains("done"), "{text}");
        assert!(format_summary(&json!({"swarms":[{"goal":"x","state":"completed"}]})).is_none());
    }
}
