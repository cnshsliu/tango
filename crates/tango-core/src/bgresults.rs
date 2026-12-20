//! What became of a background process: written when it ends, read at the next prompt.
//!
//! `bash` with `background: true` returns at once; the process goes on after the turn that
//! started it, and the result was only ever reachable by asking (`process_logs`,
//! `process_list`). So the model asked — and the asking was a poll loop, the shape the wait
//! guard exists for. This closes the loop the other way round: when a background process
//! ends, what it did is written down, and the next prompt in that directory is told, before
//! the model does anything, which processes ended since the last prompt and how. Nothing to
//! poll: the answer is in the conversation when the question would have been asked.
//!
//! One JSON line per ended process, appended to `~/.tango/bg-results/<cwd-key>.jsonl`. The
//! key is the working directory (hashed: a path is not a file name), because a background
//! process belongs to the project it was started in. Lines are pruned to the last
//! [`KEEP`] per file. Ids (`p1`, `p2`, …) restart with the serve, so a line carries the pid
//! and start time too; a line is announced once — the prompt remembers the last line it read.
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Lines kept per directory: enough for a history of the recent past, not a log.
const KEEP: usize = 200;
/// Output kept per process in the line (the tail: what a `gh run view` prints last is its
/// verdict).
const TAIL_LINES: usize = 40;
/// The most processes one prompt is told about; the rest are counted.
const ANNOUNCE_MAX: usize = 6;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The results file of the directory `cwd`, under `root` (`~/.tango` in the field).
pub fn file_under(root: &std::path::Path, cwd: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    cwd.hash(&mut h);
    root.join("bg-results").join(format!("{:016x}.jsonl", h.finish()))
}

/// The results file of the directory `cwd`.
pub fn file_for(cwd: &str) -> PathBuf {
    file_under(&crate::paths::tango_dir(), cwd)
}

/// A process ended: write it down with its completion policy (`onComplete`: `continue` or
/// `notify`), so a later reconciliation — after a restart too — can tell a process meant to be
/// offered to the model from one that only updates the Background Center. Never fails the
/// caller — a result that cannot be written is lost, not a reason to break the process that
/// ended.
#[allow(clippy::too_many_arguments)]
pub fn record(cwd: &str, id: &str, pid: u32, command: &str, exit: Option<i32>, signal: Option<&str>, started_at: u64, output: &str, on_complete: &str) {
    record_under(&crate::paths::tango_dir(), cwd, id, pid, command, exit, signal, started_at, output, on_complete);
}

#[allow(clippy::too_many_arguments)]
pub fn record_under(root: &std::path::Path, cwd: &str, id: &str, pid: u32, command: &str, exit: Option<i32>, signal: Option<&str>, started_at: u64, output: &str, on_complete: &str) {
    let tail: Vec<&str> = output.trim_end().split('\n').collect();
    let n = TAIL_LINES.min(tail.len());
    let line = line_json(id, pid, cwd, command, exit, signal, started_at, now_ms(), &tail[tail.len() - n..].join("\n"), on_complete);
    let path = file_under(root, cwd);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    text.push_str(&line.to_string());
    text.push('\n');
    // prune to the last KEEP lines while we hold the whole file anyway
    let mut lines: Vec<&str> = text.lines().collect();
    if lines.len() > KEEP {
        lines = lines.split_off(lines.len() - KEEP);
    }
    let _ = std::fs::write(&path, lines.join("\n") + "\n");
}

/// One `bgresults` line. Always written by [`record_under`] and by the tests; a line that
/// predates the `onComplete` field has none — [`crate::background::result_item`] then falls back
/// to `continue`, its historical default.
#[allow(clippy::too_many_arguments)]
fn line_json(id: &str, pid: u32, cwd: &str, command: &str, exit: Option<i32>, signal: Option<&str>, started_at: u64, ended_at: u64, output: &str, on_complete: &str) -> Value {
    json!({
        "id": id,
        "pid": pid,
        "cwd": cwd,
        "command": command,
        "exit": exit,
        "signal": signal,
        "startedAt": started_at,
        "endedAt": ended_at,
        "output": output,
        "onComplete": on_complete,
    })
}

/// The lines of `cwd`, oldest first.
pub fn read(cwd: &str) -> Vec<Value> {
    read_under(&crate::paths::tango_dir(), cwd)
}

pub fn read_under(root: &std::path::Path, cwd: &str) -> Vec<Value> {
    std::fs::read_to_string(file_under(root, cwd))
        .ok()
        .map(|s| {
            s.lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// What the next prompt is told: the processes that ended after `since_ms` (the last prompt's
/// time), as one message. None when there is nothing new.
pub fn announce(cwd: &str, since_ms: u64) -> Option<String> {
    announce_under(&crate::paths::tango_dir(), cwd, since_ms)
}

pub fn announce_under(root: &std::path::Path, cwd: &str, since_ms: u64) -> Option<String> {
    announce_filtered_under(root, cwd, since_ms, &|_| true)
}

/// [`announce_under`] keeping only the lines `keep` accepts: the serve skips a process whose
/// completion was already reconciled (handled receipt), so a result is never delivered twice.
pub fn announce_filtered(cwd: &str, since_ms: u64, keep: &dyn Fn(&Value) -> bool) -> Option<String> {
    announce_filtered_under(&crate::paths::tango_dir(), cwd, since_ms, keep)
}

pub fn announce_filtered_under(
    root: &std::path::Path,
    cwd: &str,
    since_ms: u64,
    keep: &dyn Fn(&Value) -> bool,
) -> Option<String> {
    let all = read_under(root, cwd);
    let fresh: Vec<&Value> = all
        .iter()
        .filter(|l| l["endedAt"].as_u64().is_some_and(|t| t > since_ms))
        .filter(|l| keep(l))
        .collect();
    if fresh.is_empty() {
        return None;
    }
    let mut out = String::from("[background results] These background processes ended since the last prompt in this directory — their results are here, no need to look them up:\n");
    for l in fresh.iter().take(ANNOUNCE_MAX) {
        let ended = if let Some(sig) = l["signal"].as_str() {
            format!("killed ({sig})")
        } else {
            format!(
                "exit {}",
                l["exit"].as_i64().map(|c| c.to_string()).unwrap_or_else(|| "null".into())
            )
        };
        let secs = l["endedAt"].as_u64().unwrap_or(0).saturating_sub(l["startedAt"].as_u64().unwrap_or(0)) / 1000;
        out.push_str(&format!(
            "\n{} pid {} · {} · ran {}s · {}\n",
            l["id"].as_str().unwrap_or("?"),
            l["pid"].as_u64().unwrap_or(0),
            ended,
            secs,
            l["command"].as_str().unwrap_or("")
        ));
        let output = l["output"].as_str().unwrap_or("").trim();
        if !output.is_empty() {
            out.push_str(&format!("  last lines: {}\n", indent(output, "    ")));
        }
    }
    if fresh.len() > ANNOUNCE_MAX {
        out.push_str(&format!("\n(and {} more; process_list shows them)\n", fresh.len() - ANNOUNCE_MAX));
    }
    Some(out)
}

fn indent(text: &str, pad: &str) -> String {
    text.lines().map(|l| format!("{pad}{l}")).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> String {
        let d = std::env::temp_dir().join(format!("tango-bgres-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.to_string_lossy().into_owned()
    }

    /// A root of this test's own: never the developer's `~/.tango`, and no env to set.
    fn home(tag: &str) -> PathBuf {
        let h = std::env::temp_dir().join(format!("tango-bgres-home-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&h);
        std::fs::create_dir_all(&h).unwrap();
        h
    }

    #[test]
    fn a_recorded_process_is_announced_once_and_with_its_tail() {
        let home = home("once");
        let cwd = dir("once");
        let before = now_ms();
        std::thread::sleep(std::time::Duration::from_millis(5));
        record_under(&home, &cwd, "p1", 4242, "gh run watch 1", Some(0), None, before, "a\nb\nc\ndone", "continue");
        let t = now_ms();
        let said = announce_under(&home, &cwd, before).expect("it ended after `before`");
        assert!(said.contains("p1 pid 4242"), "{said}");
        assert!(said.contains("exit 0"), "{said}");
        assert!(said.contains("gh run watch 1"), "{said}");
        assert!(said.contains("last lines:"), "{said}");
        assert!(said.contains("done"), "{said}");
        assert!(announce_under(&home, &cwd, t).is_none(), "not again after it was read");
        let _ = std::fs::remove_dir_all(&cwd);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_killed_process_says_so_and_other_directories_are_apart() {
        let home = home("kill");
        let a = dir("kill-a");
        let b = dir("kill-b");
        let t = now_ms();
        record_under(&home, &a, "p1", 1, "sleep 100", None, Some("SIGTERM"), t, "", "continue");
        let said = announce_under(&home, &a, t.saturating_sub(1)).unwrap();
        assert!(said.contains("killed (SIGTERM)"), "{said}");
        assert!(!said.contains("last lines"), "no output, no tail: {said}");
        assert!(announce_under(&home, &b, 0).is_none(), "a result belongs to its directory");
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn the_tail_is_bounded_and_the_file_is_pruned() {
        let home = home("prune");
        let cwd = dir("prune");
        let long: String = (1..=500).map(|i| i.to_string()).collect::<Vec<_>>().join("\n");
        record_under(&home, &cwd, "p1", 1, "x", Some(0), None, 0, &long, "continue");
        let lines = read_under(&home, &cwd);
        let out = lines[0]["output"].as_str().unwrap();
        assert!(out.lines().count() == TAIL_LINES, "{}", out.lines().count());
        assert!(out.ends_with("500"), "the tail, not the head: {out}");
        for _ in 0..(KEEP + 20) {
            record_under(&home, &cwd, "p1", 1, "x", Some(0), None, 0, "", "continue");
        }
        assert!(read_under(&home, &cwd).len() == KEEP, "pruned to KEEP");
        let _ = std::fs::remove_dir_all(&cwd);
    }
}
