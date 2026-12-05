//! The three gateway sources and their live catalogs (cache-first). Mirrors src/core/gateways.ts.
//! HTTP via curl(1) so the crate stays dependency-light; outcomes match the TS fetch semantics.
use crate::hygiene::est_tokens;
use crate::paths::tango_dir;
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Clone)]
pub struct Gateway {
    pub id: &'static str,
    pub label: &'static str,
    pub base_url: &'static str,
    pub key_env: &'static str,
}

pub const GATEWAYS: &[Gateway] = &[
    Gateway { id: "tknet", label: "Tknet", base_url: "https://tknet.ai/api/v1", key_env: "TKNET_API_KEY" },
    Gateway { id: "tkhub", label: "TokenHub", base_url: "https://hub.tknet.ai/v1", key_env: "HUB_TKNET_API_KEY" },
    Gateway { id: "ruaara", label: "Ruaara", base_url: "https://hub.ruaara.com/v1", key_env: "HUB_RUAARA_API_KEY" },
];

pub fn gateways() -> Vec<Gateway> {
    if let Ok(raw) = std::env::var("TANGO_GATEWAYS_JSON") {
        if let Ok(v) = serde_json::from_str::<Vec<Value>>(&raw) {
            if !v.is_empty() {
                return v
                    .iter()
                    .filter_map(|g| {
                        Some(Gateway {
                            id: Box::leak(g["id"].as_str()?.to_string().into_boxed_str()),
                            label: Box::leak(g["label"].as_str().unwrap_or("").to_string().into_boxed_str()),
                            base_url: Box::leak(g["baseUrl"].as_str()?.to_string().into_boxed_str()),
                            key_env: Box::leak(g["keyEnv"].as_str()?.to_string().into_boxed_str()),
                        })
                    })
                    .collect();
            }
        }
    }
    GATEWAYS.to_vec()
}

pub fn cache_file() -> PathBuf {
    tango_dir().join("gateway-catalog.json")
}

pub fn read_catalog_cache() -> Value {
    let mut v: Value = std::fs::read_to_string(cache_file()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(|| json!({}));
    if let Some(m) = v.as_object_mut() {
        for (old, now) in [("hub-tknet", "tkhub"), ("hub-ruaara", "ruaara")] {
            if m.contains_key(old) && !m.contains_key(now) {
                let val = m.remove(old).unwrap();
                m.insert(now.to_string(), val);
            }
        }
    }
    v
}

pub fn catalog_specs() -> Vec<Value> {
    let cache = read_catalog_cache();
    let mut out = Vec::new();
    for g in gateways() {
        let Some(c) = cache.get(g.id) else { continue };
        let Some(ids) = c["ids"].as_array() else { continue };
        for id in ids {
            let Some(id) = id.as_str() else { continue };
            out.push(json!({
                "id": format!("{}/{id}", g.id),
                "provider": g.id,
                "platform": g.label,
                "model": id,
                "api": "openai-completions",
                "baseUrl": g.base_url,
                "apiKey": g.key_env,
                "contextWindow": 128000,
                "region": "gateway",
            }));
        }
    }
    out
}

const TTL_MS: u64 = 10 * 60_000;

pub fn refresh_catalogs(now: u64) -> Vec<Value> {
    let mut cache = read_catalog_cache();
    let mut statuses = Vec::new();
    for g in gateways() {
        let key = crate::env_file::env_value(g.key_env);
        let has_key = key.is_some();
        let c = cache.get(g.id).cloned();
        let fresh = c.as_ref().and_then(|c| crate::liveness::parse_iso_ms(c["fetchedAt"].as_str().unwrap_or(""))).map(|t| (now as f64 - t) < TTL_MS as f64).unwrap_or(false);
        let mut error = c.as_ref().and_then(|c| c["error"].as_str()).map(String::from);
        if let Some(key) = key {
            if !fresh {
                let url = format!("{}/models", g.base_url.trim_end_matches('/'));
                let out = std::process::Command::new("curl")
                    .args(["-s", "-m", "3", "-H", &format!("Authorization: Bearer {key}"), &url])
                    .output();
                match out {
                    Ok(o) if o.status.success() => {
                        match serde_json::from_slice::<Value>(&o.stdout) {
                            Ok(body) => {
                                let ids: Vec<String> = body["data"].as_array().map(|a| a.iter().filter_map(|m| m["id"].as_str().map(String::from)).collect()).unwrap_or_default();
                                cache[g.id] = json!({ "fetchedAt": crate::session::iso_of(std::time::UNIX_EPOCH + std::time::Duration::from_millis(now)), "ids": ids });
                                error = None;
                            }
                            Err(e) => {
                                error = Some(e.to_string());
                                let mut entry = c.clone().unwrap_or_else(|| json!({"fetchedAt":"1970-01-01T00:00:00.000Z","ids":[]}));
                                entry["error"] = json!(error);
                                cache[g.id] = entry;
                            }
                        }
                    }
                    Ok(o) => {
                        error = Some(format!("curl exit {:?}", o.status.code()));
                        let mut entry = c.clone().unwrap_or_else(|| json!({"fetchedAt":"1970-01-01T00:00:00.000Z","ids":[]}));
                        entry["error"] = json!(error);
                        cache[g.id] = entry;
                    }
                    Err(e) => {
                        error = Some(e.to_string());
                        let mut entry = c.clone().unwrap_or_else(|| json!({"fetchedAt":"1970-01-01T00:00:00.000Z","ids":[]}));
                        entry["error"] = json!(error);
                        cache[g.id] = entry;
                    }
                }
            }
        }
        let entry = cache.get(g.id).cloned().unwrap_or_else(|| json!({}));
        statuses.push(json!({
            "id": g.id, "label": g.label, "keyEnv": g.key_env, "hasKey": has_key,
            "count": entry["ids"].as_array().map(|a| a.len()).unwrap_or(0),
            "fetchedAt": entry["fetchedAt"], "error": error,
        }));
    }
    let _ = std::fs::create_dir_all(tango_dir());
    let _ = std::fs::write(cache_file(), serde_json::to_string_pretty(&cache).unwrap() + "\n");
    statuses
}

/// Token estimate for a skill index line (name + description; path length is platform-dependent).
pub fn skill_tokens(name: &str, description: &str) -> u64 {
    est_tokens(name.len() + description.len() + 8)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_cache_keys_migrate() {
        let dir = std::env::temp_dir().join(format!("tango-gw-rs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &dir);
        std::fs::write(cache_file(), r#"{"hub-tknet":{"fetchedAt":"2026-12-04T00:00:00.000Z","ids":["m1"]}}"#).unwrap();
        let c = read_catalog_cache();
        assert!(c.get("tkhub").is_some());
        assert!(c.get("hub-tknet").is_none());
        assert_eq!(catalog_specs()[0]["id"], "tkhub/m1");
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
