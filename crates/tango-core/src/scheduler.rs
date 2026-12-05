//! Scheduled tasks (~/.tango/tasks.json) and Feishu delivery. Mirrors src/core/scheduler.ts
//! (the parts the tools and the daemon share; the loop itself lands with M5).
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
        return Err(format!("bad interval \"{s}\" — use e.g. 90m, 2h, 36h or a plain minute count"));
    };
    let n: f64 = m.get(1).unwrap().as_str().parse().unwrap_or(0.0);
    let unit = m.get(2).map(|x| x.as_str().to_lowercase()).unwrap_or_default();
    let mult = if unit == "h" { 60.0 } else if unit == "d" { 1440.0 } else { 1.0 };
    Ok(((n * mult).round() as u64).max(1))
}

pub fn load_tasks() -> Result<Vec<Value>, String> {
    if !tasks_file().exists() {
        return Ok(Vec::new());
    }
    let raw = std::fs::read_to_string(tasks_file()).map_err(|e| e.to_string())?;
    serde_json::from_str(&raw).map_err(|e| format!("{}: invalid JSON — {e}", tasks_file().display()))
}

fn save(tasks: &[Value]) -> std::io::Result<()> {
    std::fs::create_dir_all(tango_dir())?;
    std::fs::write(tasks_file(), serde_json::to_string_pretty(tasks).unwrap() + "\n")
}

pub fn add_task(t: Value) -> Result<(), String> {
    let mut tasks = load_tasks()?;
    let name = t["name"].as_str().unwrap_or("");
    if tasks.iter().any(|x| x["name"].as_str() == Some(name)) {
        return Err(format!("task \"{name}\" already exists (tango task rm {name})"));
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

pub fn slug(name: &str) -> String {
    name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect()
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
    let mut files: Vec<String> = std::fs::read_dir(&dir).ok()?.flatten().map(|f| f.file_name().to_string_lossy().to_string()).filter(|f| f.starts_with(&prefix) && f.ends_with(".jsonl")).collect();
    files.sort();
    let mut last: Option<Value> = None;
    for f in files {
        let Ok(raw) = std::fs::read_to_string(dir.join(&f)) else { continue };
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
    cfg["feishuWebhook"].as_str().map(String::from).filter(|s| !s.is_empty())
}

pub fn send_feishu(webhook: &str, title: &str, text: &str) -> Result<(), String> {
    let body = json!({"msg_type":"interactive","card":{"header":{"title":{"tag":"plain_text","content":title}},"elements":[{"tag":"markdown","content":text}]}});
    let out = std::process::Command::new("curl")
        .args(["-s", "-m", "15", "-X", "POST", "-H", "content-type: application/json", "-d", &serde_json::to_string(&body).unwrap(), "-w", "\n%{http_code}", webhook])
        .output()
        .map_err(|e| e.to_string())?;
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    let (body_txt, code) = s.rsplit_once('\n').unwrap_or((s.as_str(), "0"));
    let status: u16 = code.trim().parse().unwrap_or(0);
    let feishu_code = serde_json::from_str::<Value>(body_txt).ok().and_then(|v| v["code"].as_i64()).unwrap_or(0);
    if !(200..300).contains(&status) || feishu_code != 0 {
        return Err(format!("feishu webhook failed (HTTP {status}, code {feishu_code}): {}", body_txt.chars().take(200).collect::<String>()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
