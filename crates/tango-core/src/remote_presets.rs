//! remote-presets.ts ported: the signed living preset file — strict parse, Ed25519 verify over
//! the exact bytes, enrich-from-builtins, merge order (builtin → remote → user), diff notice.
use serde_json::{Map, Value};

pub const REMOTE_PRESETS_URL: &str = "https://tknet.ai/tango/presets.json";
pub const REMOTE_PRESETS_PUBKEY: &str = "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA1VaxIhksYGyiOqQpF6Iq2zjkxKJJRQB0o3RmRwZ1LWY=\n-----END PUBLIC KEY-----\n";
const SUPPORTED_SCHEMA: u64 = 1;

fn is_string_array(v: &Value) -> bool {
    v.as_array().map(|a| a.iter().all(|x| x.is_string())).unwrap_or(false)
}

/// The remote file, checked. Errors mirror the TS sentences exactly.
pub fn parse_remote_presets(text: &str) -> Result<Value, String> {
    let raw: Value = serde_json::from_str(text).map_err(|e| format!("presets: invalid JSON — {e}"))?;
    if !raw.is_object() {
        return Err("presets: not an object".into());
    }
    let r = raw.as_object().unwrap();
    let schema = r.get("schema").and_then(Value::as_u64).filter(|_| r.get("schema").map(|v| v.is_u64() || v.is_i64()).unwrap_or(false));
    let schema = match schema {
        Some(s) if s >= 1 => s,
        _ => return Err("presets: schema must be a positive integer".into()),
    };
    if schema > SUPPORTED_SCHEMA {
        return Err(format!("presets: schema {schema} is newer than this tango reads ({SUPPORTED_SCHEMA})"));
    }
    let mut out = Map::new();
    out.insert("schema".into(), serde_json::json!(schema));
    if let Some(u) = r.get("updatedAt").and_then(Value::as_str) {
        out.insert("updatedAt".into(), Value::String(u.to_string()));
    }
    if let Some(e) = r.get("expiresHours") {
        let ok = e.as_f64().map(|x| (1.0..=336.0).contains(&x)).unwrap_or(false);
        if !ok {
            return Err("presets: expiresHours must be 1..336".into());
        }
        out.insert("expiresHours".into(), e.clone());
    }
    if let Some(d) = r.get("default") {
        match d.as_str() {
            Some(s) if !s.is_empty() => {
                out.insert("default".into(), Value::String(s.to_string()));
            }
            _ => return Err("presets: default must be a non-empty id".into()),
        }
    }
    if let Some(rm) = r.get("remove") {
        if !is_string_array(rm) {
            return Err("presets: remove must be an array of ids".into());
        }
        out.insert("remove".into(), rm.clone());
    }
    if let Some(ps) = r.get("presets") {
        let arr = ps.as_array().ok_or("presets: presets must be an array")?;
        let mut checked: Vec<Value> = Vec::new();
        for (i, p) in arr.iter().enumerate() {
            if !p.is_object() {
                return Err(format!("presets: presets[{i}] is not an object"));
            }
            let m = p.as_object().unwrap();
            let id = m.get("id").and_then(Value::as_str).unwrap_or("");
            if id.trim().is_empty() {
                return Err(format!("presets: presets[{i}] has no id"));
            }
            for k in ["model", "baseUrl"] {
                if let Some(v) = m.get(k) {
                    match v.as_str() {
                        Some(s) if !s.trim().is_empty() => {}
                        _ => return Err(format!("presets: {id} has a bad {k}")),
                    }
                }
            }
            if let Some(a) = m.get("api") {
                if a.as_str() != Some("openai-completions") && a.as_str() != Some("anthropic-messages") {
                    return Err(format!("presets: {id} has an unknown api {}", match a { Value::String(s) => s.clone(), other => other.to_string() }));
                }
            }
            checked.push(p.clone());
        }
        out.insert("presets".into(), Value::Array(checked));
    }
    Ok(Value::Object(out))
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut buf: u32 = 0;
    let mut bits = 0u32;
    for ch in s.trim().bytes() {
        if ch == b'=' || ch == b'\n' || ch == b'\r' {
            continue;
        }
        let v = T.iter().position(|&t| t == ch)? as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

/// Ed25519 over the exact bytes; the SPKI PEM's last 32 bytes are the key.
pub fn verify_presets_signature(body: &[u8], signature_base64: &str, public_key_pem: &str) -> bool {
    let sig = match b64_decode(signature_base64) {
        Some(s) if s.len() == 64 => s,
        _ => return false,
    };
    let der = match pem_body(public_key_pem) {
        Some(d) => d,
        None => return false,
    };
    if der.len() < 32 {
        return false;
    }
    let key_bytes: [u8; 32] = match der[der.len() - 32..].try_into() {
        Ok(k) => k,
        Err(_) => return false,
    };
    let Ok(vk) = ed25519_dalek::VerifyingKey::from_bytes(&key_bytes) else { return false };
    let Ok(sig) = ed25519_dalek::Signature::from_slice(&sig) else { return false };
    use ed25519_dalek::Verifier;
    vk.verify(body, &sig).is_ok()
}

fn pem_body(pem: &str) -> Option<Vec<u8>> {
    let inner: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    b64_decode(&inner)
}

/// Fill missing knowledge fields from a built-in preset for the same model (any provider).
pub fn enrich_from_known(spec: &Value, known: &[Value]) -> Value {
    let model = match spec.get("model").and_then(Value::as_str) {
        Some(m) if !m.is_empty() => m.to_lowercase(),
        _ => return spec.clone(),
    };
    let same = match known.iter().find(|k| k.get("model").and_then(Value::as_str).map(|m| m.to_lowercase()) == Some(model.clone())) {
        Some(s) => s,
        None => return spec.clone(),
    };
    let mut out = spec.as_object().cloned().unwrap_or_default();
    for f in ["contextWindow", "maxTokens", "reasoning", "efforts", "vision"] {
        if !out.contains_key(f) {
            if let Some(v) = same.get(f) {
                out.insert(f.into(), v.clone());
            }
        }
    }
    Value::Object(out)
}

fn spread(base: Option<&Value>, over: &Value) -> Value {
    let mut out = base.and_then(Value::as_object).cloned().unwrap_or_default();
    if let Some(m) = over.as_object() {
        for (k, v) in m {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

/// built-ins → remote (remove, then merge/add) → user. Order: built-ins first, new ids in file order.
pub fn merge_presets(builtin: &[Value], remote: Option<&Value>, user: &[Value]) -> Vec<Value> {
    let mut order: Vec<String> = Vec::new();
    let mut by_id: Map<String, Value> = Map::new();
    for p in builtin {
        let id = p["id"].as_str().unwrap_or("").to_string();
        if !by_id.contains_key(&id) {
            order.push(id.clone());
        }
        by_id.insert(id, p.clone());
    }
    if let Some(r) = remote {
        if let Some(rm) = r.get("remove").and_then(Value::as_array) {
            for id in rm.iter().filter_map(Value::as_str) {
                by_id.shift_remove(id);
                order.retain(|x| x != id);
            }
        }
        if let Some(ps) = r.get("presets").and_then(Value::as_array) {
            for m in ps {
                let id = m["id"].as_str().unwrap_or("").to_string();
                let base = by_id.get(&id).cloned().unwrap_or_else(|| enrich_from_known(m, builtin));
                if !by_id.contains_key(&id) {
                    order.push(id.clone());
                }
                by_id.insert(id, spread(Some(&base), m));
            }
        }
    }
    for m in user {
        let id = m["id"].as_str().unwrap_or("").to_string();
        let base = by_id.get(&id).cloned();
        if !by_id.contains_key(&id) {
            order.push(id.clone());
        }
        by_id.insert(id, spread(base.as_ref(), m));
    }
    order.iter().filter_map(|id| by_id.get(id).cloned()).collect()
}

/// The diff for the notice: `+2 ~1 −3`.
pub fn diff_presets(before: &[Value], after: &[Value]) -> Value {
    let key = |m: &Value| serde_json::to_string(m).unwrap();
    let b: Map<String, Value> = before.iter().map(|m| (m["id"].as_str().unwrap_or("").to_string(), Value::String(key(m)))).collect();
    let a: Map<String, Value> = after.iter().map(|m| (m["id"].as_str().unwrap_or("").to_string(), Value::String(key(m)))).collect();
    let added: Vec<String> = after.iter().filter(|m| !b.contains_key(m["id"].as_str().unwrap_or(""))).map(|m| m["id"].as_str().unwrap_or("").to_string()).collect();
    let removed: Vec<String> = before.iter().filter(|m| !a.contains_key(m["id"].as_str().unwrap_or(""))).map(|m| m["id"].as_str().unwrap_or("").to_string()).collect();
    let changed: Vec<String> = after
        .iter()
        .filter(|m| {
            let id = m["id"].as_str().unwrap_or("");
            b.contains_key(id) && b.get(id) != a.get(id)
        })
        .map(|m| m["id"].as_str().unwrap_or("").to_string())
        .collect();
    let summary = format!("+{} ~{} −{}", added.len(), changed.len(), removed.len());
    serde_json::json!({"added": added, "changed": changed, "removed": removed, "summary": summary})
}

/// The last successful fetch on disk; None when missing/torn/hand-edited.
pub fn read_presets_cache_sync() -> Option<Value> {
    let file = crate::paths::tango_dir().join("presets.cache.json");
    let text = std::fs::read_to_string(file).ok()?;
    let c: Value = serde_json::from_str(&text).ok()?;
    if c.is_object() && c.get("data").is_some() {
        Some(c)
    } else {
        None
    }
}

pub fn presets_url() -> String {
    crate::env_file::env_value("TANGO_PRESETS_URL").filter(|v| !v.is_empty()).unwrap_or_else(|| REMOTE_PRESETS_URL.to_string()).trim().to_string()
}

/// Off by config (`remotePresets: false`) or env (`TANGO_PRESETS=off`).
pub fn remote_presets_enabled(cfg: &Value) -> bool {
    if crate::env_file::env_value("TANGO_PRESETS").as_deref() == Some("off") {
        return false;
    }
    cfg["remotePresets"] != Value::Bool(false)
}

/// presetsStatus: where the presets in use come from and how old the last fetch is.
pub fn presets_status(now_ms: f64, cfg: &Value) -> Value {
    let url = presets_url();
    let enabled = remote_presets_enabled(cfg);
    let cache = read_presets_cache_sync();
    let err = cache.as_ref().and_then(|c| c.get("lastError")).filter(|e| !e.is_null()).cloned();
    let fetched = cache.as_ref().and_then(|c| c["fetchedAt"].as_str()).filter(|s| !s.is_empty()).map(String::from);
    let mut o = serde_json::Map::new();
    o.insert("enabled".into(), Value::Bool(enabled));
    o.insert("url".into(), Value::String(url));
    match fetched {
        None => {
            o.insert("source".into(), "builtin".into());
        }
        Some(f) => {
            o.insert("source".into(), "remote".into());
            o.insert("fetchedAt".into(), Value::String(f.clone()));
            let age = crate::liveness::parse_iso_ms(&f).map(|t| ((now_ms - t) / 3_600_000.0 * 10.0 + 0.5).floor() / 10.0);
            o.insert("ageHours".into(), age.map(|a| serde_json::json!(a)).unwrap_or(Value::Null));
        }
    }
    if let Some(e) = err {
        o.insert("error".into(), e);
    }
    Value::Object(o)
}
