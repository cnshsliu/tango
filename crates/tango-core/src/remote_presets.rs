//! Builtin models overlaid by models.json, plus tknet `/models` liveness.
//!
//! https://tknet.ai/tango/presets.json answers with the site's HTML. Tango does not
//! fetch, verify, or cache that URL.
use serde_json::{Map, Value};

fn spread(base: Option<&Value>, over: &Value) -> Value {
    let mut out = base.and_then(Value::as_object).cloned().unwrap_or_default();
    if let Some(m) = over.as_object() {
        for (k, v) in m {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

/// Builtins first; a models.json row with the same id replaces that row.
pub fn merge_presets(builtin: &[Value], user: &[Value]) -> Vec<Value> {
    let mut order: Vec<String> = Vec::new();
    let mut by_id: Map<String, Value> = Map::new();
    for p in builtin {
        let id = p["id"].as_str().unwrap_or("").to_string();
        if !by_id.contains_key(&id) {
            order.push(id.clone());
        }
        by_id.insert(id, p.clone());
    }
    for m in user {
        let id = m["id"].as_str().unwrap_or("").to_string();
        let base = by_id.get(&id).cloned();
        if !by_id.contains_key(&id) {
            order.push(id.clone());
        }
        by_id.insert(id, spread(base.as_ref(), m));
    }
    order
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .collect()
}

const GATEWAY_TIMEOUT_MS: u64 = 3000;

static GATEWAY: std::sync::Mutex<Option<(String, std::collections::HashSet<String>, f64)>> =
    std::sync::Mutex::new(None);

pub fn is_gateway_absent(spec: &Value) -> bool {
    let g = GATEWAY.lock().unwrap();
    match g.as_ref() {
        Some((base, listed, _)) => {
            spec["provider"] == "tknet"
                && spec["baseUrl"] == base.as_str()
                && !listed.contains(spec["model"].as_str().unwrap_or(""))
        }
        None => false,
    }
}

/// One `/models` call per distinct baseUrl among the keyed tknet presets.
pub fn check_gateway_models(models: &[Value], now_ms: f64) {
    let mut targets: Vec<(String, Value)> = Vec::new();
    for m in models {
        if m["provider"] != "tknet" || crate::config::resolve_api_key(m).is_err() {
            continue;
        }
        let b = m["baseUrl"].as_str().unwrap_or("").to_string();
        if !targets.iter().any(|(x, _)| *x == b) {
            targets.push((b, m.clone()));
        }
    }
    for (base, spec) in targets {
        let url = format!("{}/models", base.trim_end_matches('/'));
        let Ok(key) = crate::config::resolve_api_key(&spec) else {
            continue;
        };
        let t = std::time::Duration::from_millis(GATEWAY_TIMEOUT_MS);
        let agent = crate::net::agent_for(&url, t, t).timeout(t).build();
        let Ok(res) = agent
            .get(&url)
            .set("Authorization", &format!("Bearer {key}"))
            .call()
        else {
            continue;
        };
        let Ok(body) = res.into_json::<Value>() else {
            continue;
        };
        let listed = body["data"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|m| m["id"].as_str())
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        *GATEWAY.lock().unwrap() = Some((base, listed, now_ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn user_models_overlay_builtins() {
        let builtin =
            vec![json!({"id":"tknet/a","provider":"tknet","model":"a","contextWindow":100})];
        let user = vec![
            json!({"id":"tknet/a","model":"renamed"}),
            json!({"id":"mine/b","provider":"openai","model":"b"}),
        ];
        let out = merge_presets(&builtin, &user);
        assert_eq!(out[0]["model"], "renamed");
        assert_eq!(out[0]["contextWindow"], 100);
        assert!(out.iter().any(|m| m["id"] == "mine/b"));
    }
}
