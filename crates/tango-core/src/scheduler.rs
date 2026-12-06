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

pub fn add_task(t: Value) -> Result<(), String> {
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

#[derive(Debug, PartialEq)]
pub struct RunResult {
    pub ok: bool,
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

fn record_run(name: &str, ts: &str, ok: bool) -> std::io::Result<()> {
    let mut stamps: Value = std::fs::read_to_string(runs_file())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}));
    stamps[name] = json!({"ts": ts, "ok": ok});
    std::fs::create_dir_all(tango_dir())?;
    std::fs::write(
        runs_file(),
        serde_json::to_string_pretty(&stamps).unwrap() + "\n",
    )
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
            },
        };
        let name = task["name"].as_str().unwrap_or("").to_string();
        let now = crate::session::iso_of(std::time::SystemTime::now());
        record_run(&name, &now, res.ok).map_err(|e| e.to_string())?;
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
        let _ = store.append(json!({"kind": "task_run", "ts": now, "ok": res.ok}));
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
