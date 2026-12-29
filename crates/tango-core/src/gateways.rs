//! The three gateway sources, Kimi Code, and their live catalogs (cache-first).
//! Mirrors src/core/gateways.ts for the three gateways; Kimi Code is a fourth live catalog.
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

/// One live `/models` source: a gateway, or Kimi Code.
#[derive(Clone)]
struct CatalogSource {
    id: &'static str,
    label: &'static str,
    base_url: &'static str,
    key_env: &'static str,
    region: &'static str,
    /// `/models` already carries context, vision, reasoning and efforts (Kimi Code).
    rich_models: bool,
}

impl From<Gateway> for CatalogSource {
    fn from(g: Gateway) -> Self {
        Self {
            id: g.id,
            label: g.label,
            base_url: g.base_url,
            key_env: g.key_env,
            region: "gateway",
            rich_models: false,
        }
    }
}

/// The context window models of a gateway's live catalog are listed with.
pub const GATEWAY_CONTEXT_WINDOW: u64 = 128_000;

pub const GATEWAYS: &[Gateway] = &[
    Gateway {
        id: "tknet",
        label: "Tknet",
        base_url: "https://tknet.ai/api/v1",
        key_env: "TKNET_API_KEY",
        site: "https://tknet.ai",
    },
    Gateway {
        id: "tkhub",
        label: "TokenHub",
        base_url: "https://hub.tknet.ai/v1",
        key_env: "HUB_TKNET_API_KEY",
        site: "https://hub.tknet.ai",
    },
    Gateway {
        id: "ruaara",
        label: "Ruaara",
        base_url: "https://hub.ruaara.com/v1",
        key_env: "HUB_RUAARA_API_KEY",
        site: "https://hub.ruaara.com",
    },
];

/// Kimi Code: a coding-plan catalog, not one of the three tknet-family gateways.
/// China endpoint; overseas is `api.kimi.ai`, which this key does not use.
pub const KIMI_CODE: Gateway = Gateway {
    id: "kimi-code",
    label: "Kimi Code",
    base_url: "https://api.kimi.com/coding/v1",
    key_env: "KIMI_CODE_API_KEY",
    site: "https://www.kimi.com/code",
};

/// Output cap for a Kimi Code catalog row. `/models` does not publish one; the
/// hand-written `models.json` rows used this so a reply cannot consume the window.
pub const KIMI_CODE_MAX_TOKENS: u64 = 32_768;

/// Sources whose model catalog tango fetches automatically once their key is set:
/// (key variable, host), in the order the startup notice names them.
const AUTO_CATALOG_KEYS: [(&str, &str); 3] = [
    ("HUB_RUAARA_API_KEY", "hub.ruaara.com"),
    ("HUB_TKNET_API_KEY", "hub.tknet.ai"),
    ("KIMI_CODE_API_KEY", "api.kimi.com"),
];

fn catalog_sources() -> Vec<CatalogSource> {
    let mut out: Vec<CatalogSource> = gateways().into_iter().map(CatalogSource::from).collect();
    out.push(CatalogSource {
        id: KIMI_CODE.id,
        label: KIMI_CODE.label,
        base_url: KIMI_CODE.base_url,
        key_env: KIMI_CODE.key_env,
        region: "cn",
        rich_models: true,
    });
    out
}

/// Whether any live-catalog source has a key, including Kimi Code.
pub fn any_catalog_key() -> bool {
    catalog_sources()
        .iter()
        .any(|s| crate::config::resolve_api_key(&json!({"id": s.id, "apiKey": s.key_env})).is_ok())
}

/// The startup notice when a hub or Kimi Code key is found: which catalogs will load on their own.
/// `(zh, en)`; `None` when none of those keys is set.
pub fn hub_key_notice() -> Option<(String, String)> {
    let found: Vec<(&str, &str)> = AUTO_CATALOG_KEYS
        .iter()
        .copied()
        .filter(|(env, _)| crate::env_file::env_value(env).is_some_and(|v| !v.trim().is_empty()))
        .collect();
    if found.is_empty() {
        return None;
    }
    let envs: Vec<&str> = found.iter().map(|(e, _)| *e).collect();
    let hosts: Vec<&str> = found.iter().map(|(_, h)| *h).collect();
    Some((
        format!(
            "检测到环境变量 {} — 将自动从 {} 加载模型",
            envs.join("、"),
            hosts.join(" / ")
        ),
        format!(
            "Found env {} — will load models from {} automatically",
            envs.join(", "),
            hosts.join(" / ")
        ),
    ))
}

pub fn gateways() -> Vec<Gateway> {
    if let Ok(raw) = std::env::var("TANGO_GATEWAYS_JSON") {
        if let Ok(v) = serde_json::from_str::<Vec<Value>>(&raw) {
            if !v.is_empty() {
                return v
                    .iter()
                    .filter_map(|g| {
                        Some(Gateway {
                            id: Box::leak(g["id"].as_str()?.to_string().into_boxed_str()),
                            label: Box::leak(
                                g["label"]
                                    .as_str()
                                    .unwrap_or("")
                                    .to_string()
                                    .into_boxed_str(),
                            ),
                            base_url: Box::leak(
                                g["baseUrl"].as_str()?.to_string().into_boxed_str(),
                            ),
                            key_env: Box::leak(g["keyEnv"].as_str()?.to_string().into_boxed_str()),
                            site: Box::leak(
                                g["site"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_string()
                                    .into_boxed_str(),
                            ),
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
    gateways()
        .into_iter()
        .find(|g| g.key_env == env)
        .or_else(|| (env == KIMI_CODE.key_env).then_some(KIMI_CODE))
}

/// How to get a key for a known source and hand it to tango (both places it is read from).
pub fn key_help(env: &str) -> Option<String> {
    let g = by_key_env(env)?;
    let env_file = crate::paths::env_file_path();
    Some(if g.site.is_empty() {
        format!(
            "set it as an environment variable (export {env}=...), put {env}=... in a .env in the project folder, or add a line {env}=... to {}",
            env_file.display()
        )
    } else {
        format!(
            "create a key at {} and set it as an environment variable (export {env}=...), put {env}=... in a .env in the project folder, or add a line {env}=... to {}",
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
        "  {:<9} {:<24} {}\n",
        KIMI_CODE.label, KIMI_CODE.site, KIMI_CODE.key_env
    ));
    m.push_str(&format!(
        "Set the variable in your system environment (export {}=..., e.g. in ~/.zshrc)\nor in tango's own env file (a line {}=... in {}).\nAny other service: add it yourself in ~/.tango/models.json (docs/reference.md, \"Model presets\").\nRun `tango --models` to see what is available.",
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
    let mut v: Value = std::fs::read_to_string(cache_file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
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

/// Model names a gateway lists that are not chat models a coding turn can use: image, speech,
/// embedding and video generators. `/models` carries no type field (only id/created/owned_by), so
/// the name is the only signal.
pub const GATEWAY_HIDDEN_PATTERNS: &[&str] = &[
    "image",
    "imagine",
    "seedream",
    "dall-e",
    "dalle",
    "flux",
    "sdxl",
    "stable-diffusion",
    "sora",
    "veo",
    "kling",
    "tts",
    "whisper",
    "speech",
    "audio",
    "embed",
    "rerank",
    "moderation",
    "transcribe",
    "video",
];

fn config_list(cfg: &Value, key: &str) -> Vec<String> {
    cfg[key]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().filter(|s| !s.is_empty()).map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a live-catalog model is left out of the pickers. `cfg` is ~/.tango/config.json:
/// `gatewayShown` (ids or substrings, case-insensitive) wins over the built-in patterns and
/// `gatewayHidden` (extra substrings).
pub fn gateway_model_hidden(model: &str, cfg: &Value) -> bool {
    let id = model.to_lowercase();
    let hits = |p: &String| id.contains(&p.to_lowercase());
    if config_list(cfg, "gatewayShown").iter().any(hits) {
        return false;
    }
    GATEWAY_HIDDEN_PATTERNS.iter().any(|p| id.contains(p))
        || config_list(cfg, "gatewayHidden").iter().any(hits)
}

pub fn catalog_specs() -> Vec<Value> {
    let cache = read_catalog_cache();
    let cfg = crate::config::load_config();
    let mut out = Vec::new();
    for g in catalog_sources() {
        let Some(c) = cache.get(g.id) else { continue };
        let Some(ids) = c["ids"].as_array() else {
            continue;
        };
        // a source lists the same id once per channel (tknet: 50 entries, 16 ids): one row per id
        let mut seen = std::collections::HashSet::new();
        for id in ids {
            let Some(id) = id.as_str() else { continue };
            if !seen.insert(id.to_string()) {
                continue;
            }
            if gateway_model_hidden(id, &cfg) {
                continue;
            }
            let meta = c["meta"].get(id);
            if g.rich_models {
                out.push(kimi_catalog_spec(&g, id, meta));
                continue;
            }
            // the gateway's own metadata when the pricing endpoint gave it: a real window, a real
            // max-output, and a real price. Falling back to the old guess only when it did not.
            let (window, max_out) = meta.map(limits_from_meta).unwrap_or((None, None));
            let rate = crate::cost::cny_rate();
            let mut spec = json!({
                "id": format!("{}/{id}", g.id),
                "provider": g.id,
                "platform": g.label,
                "model": id,
                "api": "openai-completions",
                "baseUrl": g.base_url,
                "apiKey": g.key_env,
                "contextWindow": window.unwrap_or(GATEWAY_CONTEXT_WINDOW),
                "region": g.region,
            });
            if let Some(mo) = max_out {
                spec["maxTokens"] = json!(mo);
            }
            if let Some(cost) = meta.and_then(|m| price_from_meta(m, rate)) {
                spec["cost"] = cost;
            }
            if meta.is_some_and(vision_from_meta) {
                spec["vision"] = json!(true);
            }
            out.push(spec);
        }
    }
    out
}

/// One Kimi Code `/models` row, using the metadata that endpoint already publishes.
fn kimi_catalog_spec(g: &CatalogSource, id: &str, meta: Option<&Value>) -> Value {
    let window = meta
        .and_then(|m| m["context_length"].as_u64())
        .unwrap_or(GATEWAY_CONTEXT_WINDOW);
    let mut spec = json!({
        "id": format!("{}/{id}", g.id),
        "provider": g.id,
        "platform": g.label,
        "model": id,
        "api": "openai-completions",
        "baseUrl": g.base_url,
        "apiKey": g.key_env,
        "contextWindow": window,
        "maxTokens": KIMI_CODE_MAX_TOKENS,
        "region": g.region,
    });
    if meta.is_some_and(|m| m["supports_reasoning"].as_bool() == Some(true)) {
        spec["reasoning"] = json!(true);
    }
    if meta.is_some_and(|m| m["supports_image_in"].as_bool() == Some(true)) {
        spec["vision"] = json!(true);
    }
    if let Some(efforts) = meta
        .and_then(|m| m["efforts"].as_array())
        .filter(|a| !a.is_empty())
    {
        spec["efforts"] = json!(efforts);
    }
    spec
}

/// Ids and per-model metadata from a Kimi Code `/models` body.
pub fn parse_kimi_models(body: &Value) -> (Vec<String>, serde_json::Map<String, Value>) {
    let mut ids = Vec::new();
    let mut meta = serde_json::Map::new();
    let Some(data) = body["data"].as_array() else {
        return (ids, meta);
    };
    for m in data {
        let Some(id) = m["id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        ids.push(id.to_string());
        let mut row = json!({});
        if let Some(n) = m["context_length"]
            .as_u64()
            .or_else(|| m["limit"]["context"].as_u64())
        {
            row["context_length"] = json!(n);
        }
        if m["supports_reasoning"].as_bool() == Some(true) {
            row["supports_reasoning"] = json!(true);
        }
        if m["supports_image_in"].as_bool() == Some(true) {
            row["supports_image_in"] = json!(true);
        }
        let efforts = m["think_efforts"]["valid_efforts"]
            .as_array()
            .or_else(|| m["reasoning"]["effort"]["valid"].as_array());
        if let Some(a) = efforts {
            let levels: Vec<String> = a
                .iter()
                .filter_map(|x| x.as_str().filter(|s| !s.is_empty()).map(String::from))
                .collect();
            if !levels.is_empty() {
                row["efforts"] = json!(levels);
            }
        }
        meta.insert(id.to_string(), row);
    }
    (ids, meta)
}

const TTL_MS: u64 = 10 * 60_000;

/// The pricing endpoint's metadata, folded into a catalog row. The gateway publishes the real
/// numbers (`meta.context_window`, `max_output_tokens`, and the price table in milli-credits per
/// million tokens), so a gateway model no longer has to be described by the hardcoded
/// [`GATEWAY_CONTEXT_WINDOW`] guess — which was wrong for every 1M-window model on this machine.
///
/// `mc` is 1e-8 CNY per million tokens: the endpoint's `deepseek-v4.1-flash` reports
/// `input_mc` 40_000_000 for the ¥0.40/M the price list states, and `base_input_mc ×
/// sale_discount_bp/10000` reproduces `input_mc` exactly — so the sale price is what `input_mc`
/// already carries, and the divisor is 1e8. The `cost` table Tango reads is USD per million, so
/// the conversion is `/ 1e8` to CNY then `/ rate` to USD.
pub fn price_from_meta(m: &Value, rate: f64) -> Option<Value> {
    let llm = m["type"].as_str() == Some("llm");
    if !llm {
        return None;
    }
    let per_million_usd = |mc: f64| mc / 1e8 / rate;
    let inp = m["input_mc"].as_f64().unwrap_or(0.0);
    let out = m["output_mc"].as_f64().unwrap_or(0.0);
    let cr = m["cache_read_mc"].as_f64().unwrap_or(0.0);
    let cw = m["cache_write_mc"].as_f64().unwrap_or(0.0);
    if inp == 0.0 && out == 0.0 {
        return None;
    }
    let mut c = json!({"input": per_million_usd(inp), "output": per_million_usd(out)});
    if cr > 0.0 {
        c["cacheRead"] = json!(per_million_usd(cr));
    }
    if cw > 0.0 {
        c["cacheWrite"] = json!(per_million_usd(cw));
    }
    Some(c)
}

/// The window/max-output a pricing entry declares, when it does.
pub fn limits_from_meta(m: &Value) -> (Option<u64>, Option<u64>) {
    (
        m["meta"]["context_window"].as_u64(),
        m["max_output_tokens"].as_u64(),
    )
}

/// The pricing row's `meta.vision` flag. Absent or not `true` means unmarked — tango still
/// sends images, and the TUI only skips the "not marked vision-capable" notice when this is set.
pub fn vision_from_meta(m: &Value) -> bool {
    m["meta"]["vision"].as_bool() == Some(true)
}

/// The pricing endpoint for a gateway.
///
/// It does **not** sit under the OpenAI-compatible `base_url` (`…/v1/pricing` is a 404 on both
/// hubs): it lives at the site root, `/api/v1/pricing`, beside the console that publishes it. The
/// base URL is `https://hub.tknet.ai/v1`, so the root is the base minus its trailing `/v1`.
/// Verified against the live endpoints: `https://hub.tknet.ai/api/v1/pricing` (26 entries) and
/// `https://hub.ruaara.com/api/v1/pricing` (64). `tknet.ai` answers with its SPA's HTML, so that
/// gateway simply has no metadata and keeps the fallback — which is why this is best-effort.
fn pricing_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let root = base.strip_suffix("/v1").unwrap_or(base);
    format!("{root}/api/v1/pricing")
}

/// GET {base}/pricing: the per-model metadata, keyed by model name. Best-effort — a gateway
/// without the endpoint (or a key without access) simply leaves the rows as they were.
fn fetch_pricing(base_url: &str, key: &str) -> Result<serde_json::Map<String, Value>, String> {
    let url = pricing_url(base_url);
    let t = std::time::Duration::from_millis(FETCH_MS);
    let agent = crate::net::agent_for(&url, t, t).timeout(t).build();
    let res = match agent
        .get(&url)
        .set("Authorization", &format!("Bearer {key}"))
        .call()
    {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => return Err(format!("HTTP {code}")),
        Err(e) => {
            return Err(if e.to_string().contains("timed out") {
                "The operation was aborted due to timeout".into()
            } else {
                "fetch failed".into()
            })
        }
    };
    let body: Value = res.into_json().map_err(|_| "invalid JSON".to_string())?;
    let data = body["data"].as_array().ok_or("no data")?;
    let mut out = serde_json::Map::new();
    for m in data {
        if let Some(name) = m["name"].as_str() {
            out.insert(name.to_string(), m.clone());
        }
    }
    Ok(out)
}

/// GET {base}/models with the key: the JSON body, or the fetch error text the TS side would show.
fn fetch_models_body(base_url: &str, key: &str) -> Result<Value, String> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let t = std::time::Duration::from_millis(FETCH_MS);
    let agent = crate::net::agent_for(&url, t, t).timeout(t).build();
    let res = match agent
        .get(&url)
        .set("Authorization", &format!("Bearer {key}"))
        .call()
    {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => return Err(format!("HTTP {code}")),
        Err(e) => {
            return Err(if e.to_string().contains("timed out") {
                "The operation was aborted due to timeout".into()
            } else {
                "fetch failed".into()
            })
        }
    };
    res.into_json().map_err(|e| e.to_string())
}

/// GET {base}/models with the key: the ids, or the fetch error text the TS side would show.
fn fetch_ids(base_url: &str, key: &str) -> Result<Vec<String>, String> {
    let body = fetch_models_body(base_url, key)?;
    Ok(body["data"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|m| m["id"].as_str().filter(|s| !s.is_empty()).map(String::from))
                .collect()
        })
        .unwrap_or_default())
}

const FETCH_MS: u64 = 3000;

/// Ask each keyed source for /models (cache-first); a failure keeps the last good catalog.
/// Blocks until every source answered or timed out: for the one-shot `tango --models`.
pub fn refresh_catalogs(now: u64) -> Vec<Value> {
    catalog_statuses(now, true)
}

static REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The sources' state from the cache alone, no network; a stale or missing catalog is fetched
/// on a background thread (one at a time) and lands in the cache for the next caller.
pub fn catalogs_now(now: u64) -> Vec<Value> {
    use std::sync::atomic::Ordering;
    if !REFRESHING.swap(true, Ordering::SeqCst) {
        std::thread::spawn(move || {
            catalog_statuses(now, true);
            REFRESHING.store(false, Ordering::SeqCst);
        });
    }
    catalog_statuses(now, false)
}

fn catalog_statuses(now: u64, fetch: bool) -> Vec<Value> {
    let cache = std::sync::Arc::new(std::sync::Mutex::new(read_catalog_cache()));
    let handles: Vec<_> = catalog_sources()
        .into_iter()
        .map(|g| {
            let cache = cache.clone();
            std::thread::spawn(move || {
                let spec = json!({"id": g.id, "apiKey": g.key_env});
                let key = crate::config::resolve_api_key(&spec).ok();
                let c = cache.lock().unwrap().get(g.id).cloned();
                let fresh = c.as_ref().and_then(|c| crate::liveness::parse_iso_ms(c["fetchedAt"].as_str().unwrap_or(""))).map(|t| (now as f64 - t) < TTL_MS as f64).unwrap_or(false);
                let mut error = c.as_ref().and_then(|c| c["error"].as_str()).map(String::from);
                if let (Some(key), false, true) = (&key, fresh, fetch) {
                    let fetched = if g.rich_models {
                        fetch_models_body(g.base_url, key).map(|body| {
                            let (ids, meta) = parse_kimi_models(&body);
                            (ids, meta)
                        })
                    } else {
                        fetch_ids(g.base_url, key).map(|ids| {
                            // the metadata is a separate endpoint and best-effort: losing it must
                            // not lose the ids, which are what the picker needs to work at all
                            let meta = fetch_pricing(g.base_url, key).unwrap_or_default();
                            (ids, meta)
                        })
                    };
                    match fetched {
                        Ok((ids, meta)) => {
                            cache.lock().unwrap()[g.id] = json!({ "fetchedAt": crate::session::iso_of(std::time::UNIX_EPOCH + std::time::Duration::from_millis(now)), "ids": ids, "meta": meta });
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
    if !fetch {
        return statuses; // read only: the background fetch owns the file
    }
    let cache = cache.lock().unwrap().clone();
    let _ = std::fs::create_dir_all(tango_dir());
    let mut buf = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(
        &mut buf,
        serde_json::ser::PrettyFormatter::with_indent(b" "),
    );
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

    /// The pricing endpoint's numbers, converted to the USD-per-million table Tango reads.
    /// `input_mc` is milli-credits per million tokens: 40_000_000 mc = ¥0.40/M, which at the
    /// default 6.66 rate is $0.060060.../M.
    #[test]
    fn pricing_metadata_becomes_a_cost_table() {
        let m = json!({
            "name":"deepseek-v4.1-flash","type":"llm",
            "input_mc":40_000_000.0,"output_mc":160_000_000.0,
            "cache_read_mc":800_000.0,"cache_write_mc":40_000_000.0,
            "max_output_tokens":128000,
            "meta":{"context_window":1048576,"function_call":true,"vision":true}
        });
        let cost = price_from_meta(&m, 6.66).expect("a price table");
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(near(cost["input"].as_f64().unwrap(), 0.4 / 6.66), "{cost}");
        assert!(near(cost["output"].as_f64().unwrap(), 1.6 / 6.66), "{cost}");
        assert!(
            near(cost["cacheRead"].as_f64().unwrap(), 0.008 / 6.66),
            "{cost}"
        );
        assert!(
            near(cost["cacheWrite"].as_f64().unwrap(), 0.4 / 6.66),
            "{cost}"
        );
        // the window and the output cap come out too — this is what replaces the 128K guess
        let (window, max_out) = limits_from_meta(&m);
        assert_eq!(window, Some(1_048_576));
        assert_eq!(max_out, Some(128_000));
        assert!(
            vision_from_meta(&m),
            "the pricing row's meta.vision is the mark"
        );
        assert!(!vision_from_meta(&json!({"type":"llm"})));
    }

    /// An image model, or a row with no price at all, yields no table rather than a zero one:
    /// "unpriced" and "free" must stay distinguishable.
    #[test]
    fn a_non_llm_or_unpriced_row_yields_no_table() {
        assert!(price_from_meta(&json!({"type":"image","input_mc":0.0}), 6.66).is_none());
        assert!(
            price_from_meta(&json!({"type":"llm","input_mc":0.0,"output_mc":0.0}), 6.66).is_none()
        );
        assert!(price_from_meta(&json!({"type":"llm"}), 6.66).is_none());
        // and a table with only an output price is still a table
        assert!(
            price_from_meta(&json!({"type":"llm","input_mc":0.0,"output_mc":1.0}), 6.66).is_some()
        );
        // no metadata: no window claimed (the caller falls back)
        let (w, mo) = limits_from_meta(&json!({"type":"llm"}));
        assert_eq!(w, None);
        assert_eq!(mo, None);
    }

    /// The pricing URL sits beside the models URL, for every configured gateway.
    #[test]
    fn the_pricing_url_is_at_the_site_root_not_under_v1() {
        // verified live: /v1/pricing is a 404 on both hubs; /api/v1/pricing answers
        assert_eq!(
            pricing_url("https://hub.tknet.ai/v1"),
            "https://hub.tknet.ai/api/v1/pricing"
        );
        assert_eq!(
            pricing_url("https://hub.tknet.ai/v1/"),
            "https://hub.tknet.ai/api/v1/pricing"
        );
        assert_eq!(
            pricing_url("https://hub.ruaara.com/v1"),
            "https://hub.ruaara.com/api/v1/pricing"
        );
        // a base without the /v1 suffix still resolves to the root form
        assert_eq!(
            pricing_url("https://example.com"),
            "https://example.com/api/v1/pricing"
        );
    }

    #[test]
    fn legacy_cache_keys_migrate() {
        let dir = std::env::temp_dir().join(format!("tango-gw-rs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _g = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &dir);
        std::fs::write(
            cache_file(),
            r#"{"hub-tknet":{"fetchedAt":"2026-12-04T00:00:00.000Z","ids":["m1"]}}"#,
        )
        .unwrap();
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

    #[test]
    fn non_chat_gateway_models_stay_out_of_the_catalog_unless_config_shows_them() {
        let none = json!({});
        for m in [
            "seedream-5-5",
            "grok-imagine-image-2.0",
            "gpt-image-2.6-Flare",
            "text-embedding-3-large",
            "whisper-1",
            "sora-2",
        ] {
            assert!(
                gateway_model_hidden(m, &none),
                "{m} is hidden by the built-in patterns"
            );
        }
        for m in [
            "claude-opus-5-5",
            "gpt-6.2-sol",
            "gemini-4-neon",
            "glm-5.4",
            "deepseek-chat",
        ] {
            assert!(!gateway_model_hidden(m, &none), "{m} is a chat model");
        }
        let cfg =
            json!({"gatewayShown": ["gpt-image-2.6-flare"], "gatewayHidden": ["claude-haiku"]});
        assert!(
            !gateway_model_hidden("gpt-image-2.6-flare", &cfg),
            "gatewayShown wins over the patterns"
        );
        assert!(
            gateway_model_hidden("seedream-5-5", &cfg),
            "other hidden models stay hidden"
        );
        assert!(
            gateway_model_hidden(
                "tkhub/claude-haiku-5-5"
                    .split('/')
                    .next_back()
                    .unwrap_or(""),
                &cfg
            ),
            "gatewayHidden adds a pattern"
        );
        assert!(!gateway_model_hidden("claude-opus-5-5", &cfg));
        assert!(
            !gateway_model_hidden(
                "m1",
                &json!({"gatewayShown": "oops", "gatewayHidden": [1, ""]})
            ),
            "a malformed config hides nothing extra"
        );
    }

    #[test]
    fn a_model_listed_once_per_channel_is_one_row() {
        let dir = std::env::temp_dir().join(format!("tango-gw-rs-dup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _g = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &dir);
        let ids = json!([
            "claude-opus-5",
            "claude-opus-5",
            "gpt-6.2-sol",
            "claude-opus-5",
            "gpt-6.2-sol",
            "gpt-6.2-sol",
            "claude-opus-5"
        ]);
        std::fs::write(
            cache_file(),
            format!(r#"{{"tknet":{{"fetchedAt":"2026-12-06T00:00:00.000Z","ids":{ids}}}}}"#),
        )
        .unwrap();
        assert_eq!(
            catalog_specs()
                .iter()
                .map(|m| m["id"].as_str().unwrap().to_string())
                .collect::<Vec<_>>(),
            ["tknet/claude-opus-5", "tknet/gpt-6.2-sol"],
            "first-seen order, one row per id"
        );
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn catalog_specs_skip_hidden_models() {
        let dir = std::env::temp_dir().join(format!("tango-gw-rs-filter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _g = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &dir);
        let ids = json!(["seedream-5-5", "gpt-image-2.6-sunburst", "claude-opus-5-5"]);
        std::fs::write(
            cache_file(),
            format!(r#"{{"tkhub":{{"fetchedAt":"2026-12-06T00:00:00.000Z","ids":{ids}}}}}"#),
        )
        .unwrap();
        assert_eq!(
            catalog_specs()
                .iter()
                .map(|m| m["id"].as_str().unwrap().to_string())
                .collect::<Vec<_>>(),
            ["tkhub/claude-opus-5-5"]
        );
        std::fs::write(dir.join("config.json"), r#"{"gatewayShown":["gpt-image"]}"#).unwrap();
        assert_eq!(
            catalog_specs().len(),
            2,
            "gatewayShown lists the gpt-image model again; seedream stays hidden"
        );
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ruaara's pricing feed already sets `meta.vision`; the live catalog row has to carry it
    /// or the TUI treats a vision model as unmarked (`ruaara/deepseek-v4.1-flash-1214-test`).
    #[test]
    fn catalog_specs_copy_vision_from_pricing_meta() {
        let dir = std::env::temp_dir().join(format!("tango-gw-rs-vision-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _g = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &dir);
        std::fs::write(
            cache_file(),
            r#"{
 "ruaara": {
  "fetchedAt": "2026-12-20T00:00:00.000Z",
  "ids": ["deepseek-v4.1-flash-1214-test", "text-only-chat"],
  "meta": {
   "deepseek-v4.1-flash-1214-test": {
    "type": "llm",
    "max_output_tokens": 128000,
    "meta": {"context_window": 1048576, "vision": true}
   },
   "text-only-chat": {
    "type": "llm",
    "meta": {"context_window": 128000}
   }
  }
 }
}"#,
        )
        .unwrap();
        let specs = catalog_specs();
        let vision = specs
            .iter()
            .find(|m| m["id"] == "ruaara/deepseek-v4.1-flash-1214-test")
            .expect("the test id is in the catalog");
        assert_eq!(
            vision["vision"], true,
            "pricing meta.vision becomes the catalog mark"
        );
        let text = specs
            .iter()
            .find(|m| m["id"] == "ruaara/text-only-chat")
            .expect("the unmarked id stays listed");
        assert!(
            text.get("vision").is_none() || text["vision"] != true,
            "no vision flag when the pricing row omitted it: {text}"
        );
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A stale catalog and a source that never answers: the cache-only read returns at once
    /// with the old ids, and the background fetch it starts writes the next ones.
    #[test]
    fn catalogs_now_answers_from_the_cache_while_a_slow_source_refreshes_behind() {
        use std::io::{Read, Write};
        let dir = std::env::temp_dir().join(format!("tango-gw-rs-bg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _g = crate::env_guard();
        let saved: Vec<_> = [
            "TANGO_HOME",
            "TANGO_GATEWAYS_JSON",
            "TANGO_TEST_GW_KEY",
            "KIMI_CODE_API_KEY",
        ]
        .iter()
        .map(|k| (*k, std::env::var_os(k)))
        .collect();
        // answers each request after 1.5s: slow, but inside the fetch timeout
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in listener.incoming() {
                let Ok(mut s) = s else { break };
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    let _ = s.read(&mut buf);
                    std::thread::sleep(std::time::Duration::from_millis(1500));
                    let body = r#"{"data":[{"id":"new-model"}]}"#;
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        std::env::set_var("TANGO_HOME", &dir);
        std::env::set_var("TANGO_TEST_GW_KEY", "k");
        std::env::remove_var("KIMI_CODE_API_KEY");
        std::env::set_var(
            "TANGO_GATEWAYS_JSON",
            json!([{"id": "slow", "label": "Slow", "baseUrl": format!("http://{addr}/v1"), "keyEnv": "TANGO_TEST_GW_KEY"}]).to_string(),
        );
        std::fs::write(
            cache_file(),
            r#"{"slow":{"fetchedAt":"2020-01-01T00:00:00.000Z","ids":["old-model"]}}"#,
        )
        .unwrap();
        let t = std::time::Instant::now();
        let st = catalogs_now(1_800_000_000_000);
        assert!(
            t.elapsed() < std::time::Duration::from_millis(500),
            "waited {:?}",
            t.elapsed()
        );
        assert_eq!(st[0]["count"], 1, "the cached catalog: {st:?}");
        let ids = |v: Value| v["slow"]["ids"].clone();
        assert_eq!(
            ids(read_catalog_cache()),
            json!(["old-model"]),
            "nothing fetched yet"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while ids(read_catalog_cache()) != json!(["new-model"]) {
            assert!(
                std::time::Instant::now() < deadline,
                "the background fetch never landed"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        for (k, v) in saved {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The startup notice names the hub and Kimi Code keys that are set.
    #[test]
    fn hub_keys_found_give_the_startup_notice() {
        let _g = crate::env_guard();
        let dir = std::env::temp_dir().join(format!("tango-hub-notice-rs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let names = [
            "TANGO_HOME",
            "TANGO_ENV_FROM_FILE",
            "HUB_TKNET_API_KEY",
            "HUB_RUAARA_API_KEY",
            "KIMI_CODE_API_KEY",
        ];
        let saved: Vec<_> = names
            .iter()
            .map(|k| ((*k).to_string(), std::env::var_os(k)))
            .collect();
        std::env::set_var("TANGO_HOME", &dir);
        std::env::remove_var("TANGO_ENV_FROM_FILE");
        std::env::remove_var("HUB_TKNET_API_KEY");
        std::env::remove_var("HUB_RUAARA_API_KEY");
        std::env::remove_var("KIMI_CODE_API_KEY");
        assert!(hub_key_notice().is_none(), "no hub key: no notice");
        std::env::set_var("HUB_TKNET_API_KEY", "sk-tg-one");
        let (zh, en) = hub_key_notice().unwrap();
        assert!(en.contains("Found env HUB_TKNET_API_KEY"), "{en}");
        assert!(
            en.contains("load models from hub.tknet.ai automatically"),
            "{en}"
        );
        assert!(
            !en.contains("HUB_RUAARA_API_KEY") && !en.contains("hub.ruaara.com"),
            "{en}"
        );
        assert!(
            zh.contains("HUB_TKNET_API_KEY") && zh.contains("hub.tknet.ai"),
            "{zh}"
        );
        std::env::set_var("HUB_RUAARA_API_KEY", "sk-tg-two");
        let (_, both) = hub_key_notice().unwrap();
        assert_eq!(
            both,
            "Found env HUB_RUAARA_API_KEY, HUB_TKNET_API_KEY — will load models from hub.ruaara.com / hub.tknet.ai automatically"
        );
        std::env::set_var("KIMI_CODE_API_KEY", "sk-kimi-three");
        let (_, all) = hub_key_notice().unwrap();
        assert_eq!(
            all,
            "Found env HUB_RUAARA_API_KEY, HUB_TKNET_API_KEY, KIMI_CODE_API_KEY — will load models from hub.ruaara.com / hub.tknet.ai / api.kimi.com automatically"
        );
        for (k, v) in saved {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn kimi_models_body_becomes_catalog_rows() {
        let body = json!({
            "data": [
                {
                    "id": "k3.2-flash",
                    "context_length": 1048576,
                    "supports_reasoning": true,
                    "supports_image_in": true,
                    "think_efforts": {"valid_efforts": ["low", "high", "max"]}
                },
                {
                    "id": "kimi-for-coding-highspeed",
                    "context_length": 262144,
                    "supports_reasoning": true,
                    "supports_image_in": true
                },
                {
                    "id": "k3-256k",
                    "limit": {"context": 262144},
                    "supports_reasoning": true,
                    "supports_image_in": false,
                    "reasoning": {"effort": {"valid": ["low", "high", "max"]}}
                }
            ]
        });
        let (ids, meta) = parse_kimi_models(&body);
        assert_eq!(ids, ["k3.2-flash", "kimi-for-coding-highspeed", "k3-256k"]);
        assert_eq!(meta["k3.2-flash"]["context_length"], 1048576);
        assert_eq!(meta["k3.2-flash"]["efforts"], json!(["low", "high", "max"]));
        assert!(meta["kimi-for-coding-highspeed"].get("efforts").is_none());
        assert_eq!(meta["k3-256k"]["context_length"], 262144);
        assert!(meta["k3-256k"].get("supports_image_in").is_none());

        let dir = std::env::temp_dir().join(format!("tango-kimi-catalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _g = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &dir);
        std::fs::write(
            cache_file(),
            json!({"kimi-code": {"fetchedAt": "2026-12-29T00:00:00.000Z", "ids": ids, "meta": meta}}).to_string(),
        )
        .unwrap();
        let specs = catalog_specs();
        let flash = specs
            .iter()
            .find(|m| m["id"] == "kimi-code/k3.2-flash")
            .expect("flash");
        assert_eq!(flash["provider"], "kimi-code");
        assert_eq!(flash["platform"], "Kimi Code");
        assert_eq!(flash["apiKey"], "KIMI_CODE_API_KEY");
        assert_eq!(flash["baseUrl"], "https://api.kimi.com/coding/v1");
        assert_eq!(flash["region"], "cn");
        assert_eq!(flash["contextWindow"], 1048576);
        assert_eq!(flash["maxTokens"], KIMI_CODE_MAX_TOKENS);
        assert_eq!(flash["vision"], true);
        assert_eq!(flash["reasoning"], true);
        assert_eq!(flash["efforts"], json!(["low", "high", "max"]));
        let fast = specs
            .iter()
            .find(|m| m["id"] == "kimi-code/kimi-for-coding-highspeed")
            .expect("highspeed");
        assert_eq!(fast["contextWindow"], 262144);
        assert!(fast.get("efforts").is_none());
        let k3256 = specs
            .iter()
            .find(|m| m["id"] == "kimi-code/k3-256k")
            .expect("k3-256k");
        assert!(k3256.get("vision").is_none() || k3256["vision"] != true);
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
