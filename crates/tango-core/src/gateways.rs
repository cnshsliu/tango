//! The three gateway sources and their live catalogs (cache-first). Mirrors src/core/gateways.ts.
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
    /// where an account and its API key are created
    pub site: &'static str,
}

/// The context window models of a gateway's live catalog are listed with.
pub const GATEWAY_CONTEXT_WINDOW: u64 = 128_000;

pub const GATEWAYS: &[Gateway] = &[
    Gateway { id: "tknet", label: "Tknet", base_url: "https://tknet.ai/api/v1", key_env: "TKNET_API_KEY", site: "https://tknet.ai" },
    Gateway { id: "tkhub", label: "TokenHub", base_url: "https://hub.tknet.ai/v1", key_env: "HUB_TKNET_API_KEY", site: "https://hub.tknet.ai" },
    Gateway { id: "ruaara", label: "Ruaara", base_url: "https://hub.ruaara.com/v1", key_env: "HUB_RUAARA_API_KEY", site: "https://hub.ruaara.com" },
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
                            site: Box::leak(g["site"].as_str().unwrap_or_default().to_string().into_boxed_str()),
                        })
                    })
                    .collect();
            }
        }
    }
    GATEWAYS.to_vec()
}

/// Which of the known sources a key variable belongs to.
pub fn by_key_env(env: &str) -> Option<Gateway> {
    gateways().into_iter().find(|g| g.key_env == env)
}

/// How to get a key for a known source and hand it to tango (both places it is read from).
pub fn key_help(env: &str) -> Option<String> {
    let g = by_key_env(env)?;
    let env_file = crate::paths::env_file_path();
    Some(if g.site.is_empty() {
        format!("set it as an environment variable (export {env}=...) or add a line {env}=... to {}", env_file.display())
    } else {
        format!(
            "create a key at {} and set it as an environment variable (export {env}=...) or add a line {env}=... to {}",
            g.site,
            env_file.display()
        )
    })
}

/// The message for "no key anywhere": the sources tango ships with, and how to set a key.
pub fn no_key_help() -> String {
    let env_file = crate::paths::env_file_path();
    let mut m = String::from("no model configured and no API key found in the environment.\ntango ships with these sources; create a key on its site and set the variable:\n");
    for g in gateways() {
        m.push_str(&format!("  {:<9} {:<24} {}\n", g.label, g.site, g.key_env));
    }
    m.push_str(&format!(
        "Set the variable in your system environment (export {}=..., e.g. in ~/.zshrc)\nor in tango's own env file (a line {}=... in {}).\nAny other service: add it yourself in ~/.tango/models.json (README, \"Model presets\").\nRun `tango --models` to see what is available.",
        gateways()[0].key_env,
        gateways()[0].key_env,
        env_file.display()
    ));
    m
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
                "contextWindow": GATEWAY_CONTEXT_WINDOW,
                "region": "gateway",
            }));
        }
    }
    out
}

const TTL_MS: u64 = 10 * 60_000;

/// GET {base}/models with the key: the ids, or the fetch error text the TS side would show.
fn fetch_ids(base_url: &str, key: &str) -> Result<Vec<String>, String> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let t = std::time::Duration::from_millis(FETCH_MS);
    let agent = crate::net::agent_for(&url, t, t).timeout(t).build();
    let res = match agent.get(&url).set("Authorization", &format!("Bearer {key}")).call() {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => return Err(format!("HTTP {code}")),
        Err(e) => return Err(if e.to_string().contains("timed out") { "The operation was aborted due to timeout".into() } else { "fetch failed".into() }),
    };
    let body: Value = res.into_json().map_err(|e| e.to_string())?;
    Ok(body["data"].as_array().map(|a| a.iter().filter_map(|m| m["id"].as_str().filter(|s| !s.is_empty()).map(String::from)).collect()).unwrap_or_default())
}

const FETCH_MS: u64 = 3000;

/// Ask each keyed source for /models (cache-first); a failure keeps the last good catalog.
pub fn refresh_catalogs(now: u64) -> Vec<Value> {
    let cache = std::sync::Arc::new(std::sync::Mutex::new(read_catalog_cache()));
    let handles: Vec<_> = gateways()
        .into_iter()
        .map(|g| {
            let cache = cache.clone();
            std::thread::spawn(move || {
                let spec = json!({"id": g.id, "apiKey": g.key_env});
                let key = crate::config::resolve_api_key(&spec).ok();
                let c = cache.lock().unwrap().get(g.id).cloned();
                let fresh = c.as_ref().and_then(|c| crate::liveness::parse_iso_ms(c["fetchedAt"].as_str().unwrap_or(""))).map(|t| (now as f64 - t) < TTL_MS as f64).unwrap_or(false);
                let mut error = c.as_ref().and_then(|c| c["error"].as_str()).map(String::from);
                if let (Some(key), false) = (&key, fresh) {
                    match fetch_ids(g.base_url, key) {
                        Ok(ids) => {
                            cache.lock().unwrap()[g.id] = json!({ "fetchedAt": crate::session::iso_of(std::time::UNIX_EPOCH + std::time::Duration::from_millis(now)), "ids": ids });
                            error = None;
                        }
                        Err(e) => {
                            let mut entry = c.clone().unwrap_or_else(|| json!({"fetchedAt":"1970-01-01T00:00:00.000Z","ids":[]}));
                            entry["error"] = json!(e);
                            cache.lock().unwrap()[g.id] = entry;
                            error = Some(e);
                        }
                    }
                }
                let entry = cache.lock().unwrap().get(g.id).cloned().unwrap_or(Value::Null);
                let mut st = json!({"id": g.id, "label": g.label, "keyEnv": g.key_env, "hasKey": key.is_some(), "count": entry["ids"].as_array().map(|a| a.len()).unwrap_or(0)});
                if let Some(f) = entry.get("fetchedAt").filter(|v| !v.is_null()) {
                    st["fetchedAt"] = f.clone();
                }
                if let Some(e) = error {
                    st["error"] = json!(e);
                }
                st
            })
        })
        .collect();
    let statuses: Vec<Value> = handles.into_iter().filter_map(|h| h.join().ok()).collect();
    let cache = cache.lock().unwrap().clone();
    let _ = std::fs::create_dir_all(tango_dir());
    let mut buf = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, serde_json::ser::PrettyFormatter::with_indent(b" "));
    if serde::Serialize::serialize(&cache, &mut ser).is_ok() {
        buf.push(b'\n');
        let _ = std::fs::write(cache_file(), buf);
    }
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
