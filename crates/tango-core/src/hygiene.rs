//! Context hygiene usage tracking: last use / first sight per skill and MCP server.
//! Mirrors src/core/hygiene.ts.
use crate::paths::tango_dir;
use serde_json::{json, Map, Value};
use std::path::PathBuf;

pub fn usage_file() -> PathBuf {
    tango_dir().join("usage.json")
}

pub fn load_usage() -> Value {
    std::fs::read_to_string(usage_file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({"skills":{},"mcp":{},"seen":{"skills":{},"mcp":{}}}))
}

fn save_usage(u: &Value) -> std::io::Result<()> {
    std::fs::create_dir_all(tango_dir())?;
    std::fs::write(
        usage_file(),
        serde_json::to_string_pretty(u).unwrap() + "\n",
    )
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn mark_used(kind: &str, name: &str) -> std::io::Result<()> {
    let mut u = load_usage();
    u[kind][name] = json!(now_ms());
    if u["seen"][kind][name].is_null() {
        u["seen"][kind][name] = json!(now_ms());
    }
    save_usage(&u)
}

pub fn mark_seen(kind: &str, names: &[String]) -> std::io::Result<()> {
    let mut u = load_usage();
    let mut changed = false;
    for n in names {
        if u["seen"][kind][n].is_null() {
            u["seen"][kind][n] = json!(now_ms());
            changed = true;
        }
    }
    if changed {
        save_usage(&u)?;
    }
    Ok(())
}

pub fn est_tokens(chars: usize) -> u64 {
    (chars as f64 / 3.5).round() as u64
}

pub fn item_age_days(u: &Value, kind: &str, name: &str, now: u64) -> u64 {
    let at = u[kind][name]
        .as_u64()
        .or_else(|| u["seen"][kind][name].as_u64())
        .unwrap_or(now);
    (now.saturating_sub(at)) / 86_400_000
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn age_and_estimate() {
        let now = 1_000_000_000_000u64;
        let u = json!({"skills":{"a": now - 20*86_400_000},"mcp":{},"seen":{"skills":{"b": now - 3*86_400_000},"mcp":{}}});
        assert_eq!(item_age_days(&u, "skills", "a", now), 20);
        assert_eq!(item_age_days(&u, "skills", "b", now), 3);
        assert_eq!(item_age_days(&u, "skills", "c", now), 0);
        assert_eq!(est_tokens(35), 10);
    }
}
