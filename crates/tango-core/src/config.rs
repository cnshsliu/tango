//! Global config (~/.tango/config.json), key resolution and model picking.
//! Mirrors src/core/config.ts + models/util.ts (M2a: global layer; project layers and the
//! remote/catalog layers land with their milestones). Built-ins come from shared/builtin-models.json
//! so TS and Rust read one table.
use crate::env_file::env_value;
use crate::fs_retry::rename_retry;
use crate::paths::tango_dir;
use serde_json::{json, Map, Value};
use std::path::PathBuf;

pub fn config_path() -> PathBuf {
    tango_dir().join("config.json")
}

pub fn load_config() -> Value {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| Value::Object(Map::new()))
}

/// Merge over what is on disk, owner-only mode, tmp+rename so a reader never sees half a file.
pub fn save_config(cfg: &Value) -> std::io::Result<()> {
    let dir = tango_dir();
    std::fs::create_dir_all(&dir)?;
    let path = config_path();
    let disk = load_config();
    let mut merged = match disk {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    if let Value::Object(add) = cfg {
        for (k, v) in add {
            merged.insert(k.clone(), v.clone());
        }
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(
        &tmp,
        serde_json::to_string_pretty(&Value::Object(merged)).unwrap() + "\n",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    rename_retry(&tmp, &path)
}

const ENV_NAME: &str = r"^[A-Z_][A-Z0-9_]*$";

/// Whether a value reads like a label rather than a credential: a model id with words after it
/// (`apikeyfan-max/claude-opus-5-5 apiKey`), a note, a placeholder. Such a value is sent as the
/// key and fails every request, so it is refused by name. A key tango cannot recognize is still
/// accepted — keys vary, and only the provider knows what one looks like — so the test is for
/// words, not for length: a value holding a space, or a word that is not a key's own alphabet.
fn reads_like_a_label(k: &str) -> bool {
    k.chars().any(|c| c.is_whitespace())
        || k
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
            .any(|w| {
                !w.is_empty()
                    && w.len() > 8
                    && w.chars().all(|c| c.is_ascii_alphabetic())
                    && w.to_lowercase() == "apikey"
            })
}

pub fn key_env_name(spec: &Value) -> Option<String> {
    let k = spec["apiKey"].as_str()?;
    regex::Regex::new(ENV_NAME)
        .unwrap()
        .is_match(k)
        .then(|| k.to_string())
}

/// The spec's key: the named variable (project `.env`, then `~/.tango/env`, then the
/// environment) or the literal apiKey.
pub fn resolve_api_key(spec: &Value) -> Result<String, String> {
    let id = spec["id"].as_str().unwrap_or("?");
    // a login session owns its provider: while logged in, that is the only credential its
    // models use (their own apiKey and env included); presets apply again after logout
    if grok_session_applies(spec) && crate::grok_auth::read_entry().is_some() {
        return crate::grok_auth::access_token().map_err(|e| format!("{id}: {e}"));
    }
    if let Some(k) = spec["apiKey"].as_str() {
        if k.starts_with('$') {
            return Err(format!(
                "{id}: apiKey \"{k}\": write the variable name without \"$\" ({})",
                &k[1..]
            ));
        }
        if let Some(env) = key_env_name(spec) {
            // the model's own key first, then (on xAI's models) the Grok login session
            if let Some(v) = env_value(&env).or_else(|| grok_session(spec).ok()) {
                return Ok(v);
            }
            let mut msg = format!("{id}: environment variable {env} is not set");
            // a source tango ships with says where its key comes from
            if let Some(h) = crate::gateways::key_help(&env) {
                msg.push_str(&format!(" — {h}"));
            } else {
                msg.push_str(&format!(
                    " (export it, add a {env}=… line to {}, or put {env}=… in a .env in this project)",
                    crate::paths::env_file_path().display()
                ));
            }
            if spec["provider"] == "xai" {
                msg.push_str(" — or log in to Grok: tango login grok");
            }
            return Err(msg);
        }
        if !k.is_empty() {
            return Ok(k.to_string());
        }
    }
    match grok_session(spec) {
        Ok(k) => Ok(k),
        Err(e) if spec["provider"] == "xai" => Err(format!("{id}: {e}")),
        Err(_) => Err(format!("{id}: no apiKey configured")),
    }
}

/// The Grok login session stands in for a key on xAI's own models only.
fn grok_session(spec: &Value) -> Result<String, String> {
    if !grok_session_applies(spec) {
        return Err("not an xai model".into());
    }
    crate::grok_auth::access_token()
}

pub fn has_key(spec: &Value) -> bool {
    key_problem(spec).is_none()
}

/// Why a model cannot run: no credential, or a login session that does not offer this model.
pub fn key_problem(spec: &Value) -> Option<String> {
    resolve_api_key(spec).err().or_else(|| {
        if !grok_session_applies(spec) || crate::grok_auth::read_entry().is_none() {
            return None;
        }
        let ids: Vec<String> = crate::grok_auth::session_models()?;
        (!crate::grok_auth::session_offers(spec, &ids)).then(|| {
            let model = spec["model"].as_str().filter(|m| !m.is_empty()).unwrap_or("this model");
            format!("{}: your Grok login does not include {model} (tango logout grok uses XAI_API_KEY instead)", spec["id"].as_str().unwrap_or("?"))
        })
    })
}

fn grok_session_applies(spec: &Value) -> bool {
    spec["provider"] == "xai"
}

/// Plain subsequence, case-insensitive: "glm54" matches "zhipu-plan/glm-5.4".
pub fn fuzzy_match(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let needle: Vec<char> = needle.chars().collect();
    let mut i = 0;
    for c in haystack.to_lowercase().chars() {
        if c == needle[i] {
            i += 1;
            if i == needle.len() {
                return true;
            }
        }
    }
    false
}

/// Built-ins (shared/builtin-models.json) then ~/.tango/models.json; later layer wins on id
/// (until a keyed gateway's live `/models` row replaces a `models.json` row whole — see
/// `fold_live_catalog`).
/// loadModels, lenient: an unreadable models.json yields an empty list (TS callers' `.catch(() => [])`).
pub fn load_models() -> Vec<Value> {
    try_load_models().unwrap_or_default()
}

/// loadModels: a models.json that is not valid JSON is an error naming the file.
pub fn try_load_models() -> Result<Vec<Value>, String> {
    if crate::swarm_model_stdio::enabled() {
        // synthetic, in-memory spec: no builtin catalog, models.json or key file is read
        return Ok(vec![crate::swarm_model_stdio::spec()]);
    }
    let mut builtin: Vec<Value> =
        serde_json::from_str(include_str!("../../../shared/builtin-models.json"))
            .unwrap_or_default();
    // address and key variable live on the gateway; the file's copies do not win
    stamp_gateway_source(&mut builtin);
    // like readJson: a missing or unparsable models.json counts as none
    let path = tango_dir().join("models.json");
    let user: Vec<Value> = match std::fs::read_to_string(&path) {
        Err(_) => vec![],
        Ok(t) => match serde_json::from_str::<Value>(&t) {
            Ok(Value::Array(a)) => a,
            Ok(_) => vec![],
            Err(e) => return Err(format!("{}: invalid JSON — {e}", path.to_string_lossy())),
        },
    };
    // a key that cannot be an environment-variable name and is not a key either is a typo that
    // would otherwise go out as the credential: name the model and the field instead
    for m in &user {
        let id = m["id"].as_str().unwrap_or("?");
        if let Err(e) = crate::modelutil::validate_billing(m) {
            return Err(format!("{}: model {id}: {e}", path.to_string_lossy()));
        }
        let k = m["apiKey"].as_str().unwrap_or("");
        if k.is_empty()
            || key_env_name(&serde_json::json!({"apiKey": k})).is_some()
            || !reads_like_a_label(k)
        {
            continue;
        }
        return Err(format!(
            "{}: apiKey \"{k}\" is neither an environment-variable name nor a key — \
             write the variable it holds, e.g. \"APIKEY_FAN_API_KEY\" ({})",
            id, path.to_string_lossy()
        ));
    }
    let base = crate::remote_presets::merge_presets(&builtin, &user);
    let models = fold_live_catalog(base, &builtin, &user, &crate::gateways::catalog_specs());
    // then the Grok login session's own list, appended rather than folded in: a login is all it
    // takes (no preset has to name those models), and an xai entry that is not in the session's
    // list (one that takes XAI_API_KEY) stays; a preset or models.json entry wins on id
    let known: std::collections::HashSet<String> = models.iter().filter_map(|m| m["id"].as_str().map(String::from)).collect();
    let extra: Vec<Value> = crate::grok_auth::session_specs().into_iter().filter(|m| !known.contains(m["id"].as_str().unwrap_or(""))).collect();
    // local inference services: read from ~/.tango/local-models.json on every load, never
    // merged into models.json; a row already named by another source is left out
    let known: std::collections::HashSet<String> = known
        .into_iter()
        .chain(extra.iter().filter_map(|m| m["id"].as_str().map(String::from)))
        .collect();
    let local: Vec<Value> = local_models_from(&crate::paths::local_models_path())
        .into_iter()
        .filter(|m| !known.contains(m["id"].as_str().unwrap_or("")))
        .collect();
    Ok(models.into_iter().chain(extra).chain(local).collect())
}

/// Rows the local-models skill wrote to a local-models file. Lenient by design: a missing or
/// unreadable file is no local models; malformed rows or ids outside `local/` are skipped.
pub fn local_models_from(path: &std::path::Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return vec![];
    };
    let Ok(Value::Array(rows)) = serde_json::from_str::<Value>(&text) else {
        return vec![];
    };
    let mut seen = std::collections::HashSet::new();
    rows.into_iter()
        .filter(|m| {
            let Some(id) = m["id"].as_str() else { return false };
            if !id.starts_with("local/") || id.len() <= "local/".len() {
                return false;
            }
            if !m["model"].as_str().is_some_and(|s| !s.is_empty())
                || !m["baseUrl"].as_str().is_some_and(|u| !u.trim().is_empty())
            {
                return false;
            }
            seen.insert(id.to_string())
        })
        .collect()
}

/// A gateway source that has a cached `/models` list is listed from that cache alone.
/// Every fetched row replaces a `models.json` row with the same id **whole**: the key's own
/// answer wins, and the user's fields neither win nor backfill it — except the user's `billing`
/// policy, which no gateway catalog supplies and which is preserved by id. An offline preset with the
/// same id only adds the fields `/models` does not send — price, context and reasoning. A
/// `models.json` row whose id the fetched list does not name stays untouched, as do entries
/// for providers with no live catalog; with no cache, the presets stay so a start still has
/// the offline default.
///
/// Fetched rows are backfilled from the built-in presets only (`presets` is the stamped
/// built-in table): those carry the price-checked numbers `/models` does not send. A
/// `models.json` row never backfills a fetched row except for that explicit `billing` policy.
/// The fields a preset can supply:
/// a `contextWindow` without one falls back to 128K and auto-compacts too early, a missing
/// `cost` hides every amount, and a missing `maxTokens` truncates long replies.
pub const BACKFILL_KEYS: &[&str] = &[
    "contextWindow",
    "maxTokens",
    "cost",
    "reasoning",
    "vision",
    "efforts",
];

pub fn fold_live_catalog(
    base: Vec<Value>,
    presets: &[Value],
    user: &[Value],
    catalog: &[Value],
) -> Vec<Value> {
    let user_ids: std::collections::HashSet<String> = user
        .iter()
        .filter_map(|m| m["id"].as_str().map(String::from))
        .collect();
    let mut by_provider: std::collections::BTreeMap<String, Vec<&Value>> =
        std::collections::BTreeMap::new();
    for spec in catalog {
        let Some(provider) = spec["provider"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        if spec["id"].as_str().unwrap_or("").is_empty() {
            continue;
        }
        by_provider
            .entry(provider.to_string())
            .or_default()
            .push(spec);
    }
    if by_provider.is_empty() {
        return base;
    }
    let prior: std::collections::HashMap<String, Value> = presets
        .iter()
        .filter_map(|m| m["id"].as_str().map(|id| (id.to_string(), m.clone())))
        .collect();
    // The sole user-policy exception to whole-row replacement: a gateway catalog does not
    // describe how the account is billed, so keep an explicitly annotated billing kind by id.
    let user_billing: std::collections::HashMap<String, Value> = user
        .iter()
        .filter_map(|m| {
            let id = m["id"].as_str()?.to_string();
            m.get("billing")
                .filter(|billing| !billing.is_null())
                .map(|billing| (id, billing.clone()))
        })
        .collect();
    let live_ids: std::collections::HashSet<&str> =
        catalog.iter().filter_map(|s| s["id"].as_str()).collect();
    let mut emitted = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut emit = |provider: &str, out: &mut Vec<Value>| {
        if !emitted.insert(provider.to_string()) {
            return;
        }
        for spec in by_provider.get(provider).into_iter().flatten() {
            let id = spec["id"].as_str().unwrap_or("");
            let mut row = (*spec).clone();
            if let Some(prev) = prior.get(id) {
                for key in BACKFILL_KEYS {
                    if prev.get(key).is_some_and(|v| !v.is_null()) {
                        row[key] = prev[key].clone();
                    }
                }
            }
            if let Some(billing) = user_billing.get(id) {
                row["billing"] = billing.clone();
            }
            out.push(row);
        }
    };
    for m in &base {
        let provider = m["provider"].as_str().unwrap_or("");
        let id = m["id"].as_str().unwrap_or("");
        let shadowed = user_ids.contains(id) && live_ids.contains(id);
        if by_provider.contains_key(provider) {
            emit(provider, &mut out);
            if user_ids.contains(id) && !shadowed {
                // the fetched list does not name this user row: it stays untouched
                out.push(m.clone());
            }
            continue;
        }
        if shadowed {
            // fetched under another provider: the fetched row already won on id
            continue;
        }
        out.push(m.clone());
    }
    for provider in by_provider.keys() {
        emit(provider, &mut out);
    }
    out
}

fn stamp_gateway_source(models: &mut [Value]) {
    let gateways = crate::gateways::gateways();
    for m in models.iter_mut() {
        let Some(provider) = m["provider"].as_str() else {
            continue;
        };
        let Some(g) = gateways.iter().find(|g| g.id == provider) else {
            continue;
        };
        m["baseUrl"] = Value::String(g.base_url.to_string());
        m["apiKey"] = Value::String(g.key_env.to_string());
        m["platform"] = Value::String(g.label.to_string());
    }
}

/// Group names `/model ` always offers, so the idea of a group is visible before any is
/// configured. They are suggestions, not built-ins: nothing uses them until `groups` defines
/// them. `fast` is the everyday list (cheap, quick), `smart` the one for hard problems.
pub const SUGGESTED_GROUPS: &[&str] = &["fast", "smart"];

/// The names `/model ` completes for groups: every group that has members, plus the suggested
/// ones. The second list is those of them that cannot be used yet (not defined, or empty):
/// choosing one explains how to set it up instead of switching.
pub fn offered_groups(groups: &Value, models: &[Value]) -> (Vec<String>, Vec<String>) {
    let mut names: Vec<String> = groups
        .as_object()
        .map(|m| {
            m.iter()
                .filter(|(_, v)| v.as_array().is_some_and(|a| !a.is_empty()))
                .map(|(k, _)| k.clone())
                .collect()
        })
        .unwrap_or_default();
    for s in SUGGESTED_GROUPS {
        if !names.iter().any(|n| n == s) {
            names.push((*s).to_string());
        }
    }
    names.sort();
    let missing = names
        .iter()
        .filter(|n| model_chain(&json!(n), models, groups).is_err())
        .cloned()
        .collect();
    (names, missing)
}

/// A suggested group that was named but is not set up: the short line the command fails with.
/// The long explanation travels beside it, in the failed reply's `help`.
pub fn group_missing_short(name: &str, zh: bool) -> String {
    if zh {
        format!("模型组 \"{name}\" 还没有配置")
    } else {
        format!("Model group \"{name}\" is not set up")
    }
}

/// What a person reads after choosing a group that `config.json` does not define: what a group
/// is for, what the two suggested names mean, and the exact lines to add, with model ids they
/// already have. `ids` are the models on this machine, best ones first for the examples.
pub fn group_help(name: &str, ids: &[String], zh: bool) -> String {
    let example = |i: usize| ids.get(i).cloned().unwrap_or_else(|| "provider/model".to_string());
    let (a, b) = (example(0), example(1.min(ids.len().saturating_sub(1))));
    if zh {
        format!(
            "模型组 \"{name}\" 还没有配置。\n\n\
             模型组是 config.json 的 `groups` 里的一张有序名单：平时用第一个，它失败（余额不足、密钥失效、超时、反复重读同一个文件）时自动换下一个，这一轮不中断。`fast`、`smart` 只是两个常用的名字，不是内置的——不写进配置就没有任何作用。\n\n\
             - `fast`：日常用，便宜、快的模型\n\
             - `smart`：难题用，能力最强的模型\n\n\
             在 ~/.tango/config.json 里加上（名字换成你的模型 id）：\n\n\
             \"groups\": {{\n\
             \"fast\": [\"{a}\"],\n\
             \"smart\": [\"{b}\", \"{a}\"],\n\
             }}\n\n\
             也可以给单个项目配：项目里的 .tango/config.json 同样认 `groups`。写好后 `/model {name}` 即可切到这一组；`/config` 能看到当前生效的配置。"
        )
    } else {
        format!(
            "Model group \"{name}\" is not configured.\n\n\
             A group is an ordered list under `groups` in config.json: the first model is the one used, and when it fails (out of balance, a dead key, a timeout, rereading one file over and over) tango moves to the next without ending the turn. `fast` and `smart` are just two common names, not built in: until `groups` defines them they do nothing.\n\n\
             - `fast`: the everyday models, cheap and quick\n\
             - `smart`: the strongest model, for the hard problems\n\n\
             Add this to ~/.tango/config.json (with your own model ids):\n\n\
             \"groups\": {{\n\
             \"fast\": [\"{a}\"],\n\
             \"smart\": [\"{b}\", \"{a}\"],\n\
             }}\n\n\
             A project can define its own in its .tango/config.json, the same `groups` key. Then `/model {name}` selects it; `/config` shows what is in force."
        )
    }
}

/// Ids named by a config value, in order. A string containing `/` is one model id. A string
/// without `/` is a name in `groups`. An array is model ids and nothing else.
pub fn model_chain(value: &Value, models: &[Value], groups: &Value) -> Result<Vec<Value>, String> {
    let ids = match value {
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                return Err("empty model".into());
            }
            if s.contains('/') {
                vec![s.to_string()]
            } else {
                let Some(list) = groups.get(s).and_then(Value::as_array) else {
                    return Err(format!("unknown model group \"{s}\""));
                };
                let ids: Vec<String> = list
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                if ids.is_empty() {
                    return Err(format!("model group \"{s}\" is empty"));
                }
                ids
            }
        }
        Value::Array(a) => {
            if a.is_empty() {
                return Err("empty model list".into());
            }
            let mut ids = Vec::new();
            for v in a {
                let Some(s) = v.as_str() else {
                    return Err("a model list holds model ids".into());
                };
                if !s.contains('/') {
                    return Err(format!(
                        "\"{s}\" is not a model id; name a group on its own, or list ids like provider/name"
                    ));
                }
                ids.push(s.to_string());
            }
            ids
        }
        _ => return Err("model must be an id, a group name, or a list of ids".into()),
    };
    let mut out = Vec::new();
    let mut missing = Vec::new();
    for id in &ids {
        match models.iter().find(|m| m["id"].as_str() == Some(id.as_str())) {
            Some(m) => out.push(m.clone()),
            None => missing.push(id.clone()),
        }
    }
    if out.is_empty() {
        return Err(format!(
            "no usable model ({})",
            if missing.is_empty() {
                "empty".to_string()
            } else {
                format!("missing: {}", missing.join(", "))
            }
        ));
    }
    Ok(out)
}

/// The group name this session is walking, when `-m` or config `model` names one.
/// An id, a fuzzy pick, or a bare list of ids is `None`.
pub fn session_group(cfg: &Value, wanted: Option<&str>) -> Option<String> {
    let name = wanted
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| cfg["model"].as_str().map(str::to_string))?;
    if name.contains('/') {
        return None;
    }
    cfg["groups"]
        .get(&name)
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .map(|_| name)
}

/// The ordered specs for this session. `-m provider/name` and a fuzzy pick pin one model.
/// `-m group`, or config `model` set to a group name or a list, keeps the whole list.
pub fn session_chain(
    cfg: &Value,
    models: &[Value],
    wanted: Option<&str>,
    picked: &Value,
) -> Vec<Value> {
    if let Some(w) = wanted.map(str::trim).filter(|s| !s.is_empty()) {
        if !w.contains('/') {
            if let Ok(c) = model_chain(&json!(w), models, &cfg["groups"]) {
                return c;
            }
        }
        return vec![picked.clone()];
    }
    let m = &cfg["model"];
    let groupish = m.is_array()
        || m.as_str()
            .is_some_and(|s| !s.contains('/') && cfg["groups"].get(s).is_some());
    if groupish {
        if let Ok(c) = model_chain(m, models, &cfg["groups"]) {
            return c;
        }
    }
    vec![picked.clone()]
}

/// Exact id, then a group name, then fuzzy (every whitespace word a subsequence), else config default, else first keyed.
pub fn pick_model(models: &[Value], cfg: &Value, wanted: Option<&str>) -> Result<Value, String> {
    if crate::swarm_model_stdio::enabled() {
        if let Some(w) = wanted.map(str::trim).filter(|s| !s.is_empty()) {
            if w != crate::swarm_model_stdio::MODEL_ID {
                return Err(crate::swarm_model_stdio::refusal_message(w));
            }
        }
        return Ok(crate::swarm_model_stdio::spec());
    }
    let q = wanted
        .map(String::from)
        .or_else(|| cfg["model"].as_str().map(String::from))
        .map(|q| {
            q.replace("hub-tknet/", "tkhub/")
                .replace("hub-ruaara/", "ruaara/")
        });
    if let Some(q) = q {
        if let Some(m) = models.iter().find(|m| m["id"].as_str() == Some(q.as_str())) {
            return Ok(m.clone());
        }
        if !q.contains('/') {
            if let Ok(c) = model_chain(&json!(q), models, &cfg["groups"]) {
                if let Some(m) = c.first() {
                    return Ok(m.clone());
                }
            }
        }
        let words: Vec<String> = q
            .to_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();
        let hit = |id: &str| words.iter().all(|w| fuzzy_match(id, w));
        let hits: Vec<&Value> = models
            .iter()
            .filter(|m| hit(m["id"].as_str().unwrap_or("")))
            .collect();
        if hits.len() == 1 {
            return Ok(hits[0].clone());
        }
        let ql = q.to_lowercase();
        let mut ranked = hits.clone();
        ranked.sort_by_key(|m| !m["id"].as_str().unwrap_or("").to_lowercase().contains(&ql));
        if ranked.len() > 1 {
            let names: Vec<String> = ranked
                .iter()
                .take(6)
                .map(|m| m["id"].as_str().unwrap_or("").to_string())
                .collect();
            return Err(format!(
                "ambiguous model \"{q}\": {}{}",
                names.join(", "),
                if ranked.len() > 6 { " …" } else { "" }
            ));
        }
        let near: Vec<String> = models
            .iter()
            .filter(|m| {
                hit(m["id"]
                    .as_str()
                    .unwrap_or("")
                    .rsplit('/')
                    .next()
                    .unwrap_or(""))
            })
            .take(6)
            .map(|m| m["id"].as_str().unwrap_or("").to_string())
            .collect();
        return Err(format!(
            "unknown model \"{q}\"{}. Run `tango --models` to list what is available.",
            if near.is_empty() {
                String::new()
            } else {
                format!(". Did you mean: {}?", near.join(", "))
            }
        ));
    }
    if wanted.is_none() && cfg["model"].is_array() {
        if let Ok(c) = model_chain(&cfg["model"], models, &cfg["groups"]) {
            if let Some(m) = c.first() {
                return Ok(m.clone());
            }
        }
    }
    if let Some(m) = models.iter().find(|m| has_key(m)) {
        return Ok(m.clone());
    }
    Err(crate::gateways::no_key_help())
}

/// Offline selection first; a keyed gateway with no usable cached model gets one live catalog
/// fetch. This bootstraps fresh TokenHub/Ruaara-only installs without networking on normal starts.
pub fn pick_model_with_catalogs(
    cfg: &Value,
    wanted: Option<&str>,
) -> Result<(Vec<Value>, Value), String> {
    if crate::swarm_model_stdio::enabled() {
        // never inspect gateway keys or fetch a live catalog in swarm stdio mode
        let models = try_load_models()?;
        let model = pick_model(&models, cfg, wanted)?;
        return Ok((models, model));
    }
    let mut models = try_load_models()?;
    match pick_model(&models, cfg, wanted) {
        Ok(model) => Ok((models, model)),
        Err(first_error) => {
            let keyed = crate::gateways::gateways().iter().any(|g| {
                resolve_api_key(&serde_json::json!({"id": g.id, "apiKey": g.key_env})).is_ok()
            });
            if !keyed {
                return Err(first_error);
            }
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            crate::gateways::refresh_catalogs(now);
            models = try_load_models()?;
            let model = pick_model(&models, cfg, wanted)?;
            Ok((models, model))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_suggested_groups_are_offered_before_they_exist_and_marked_missing() {
        let models = vec![json!({"id": "tknet/a"}), json!({"id": "tknet/b"})];
        // nothing configured: both suggested names are offered, both unusable
        let (names, missing) = offered_groups(&json!({}), &models);
        assert_eq!(names, ["fast", "smart"]);
        assert_eq!(missing, ["fast", "smart"]);
        // `smart` defined: offered and usable; `fast` still missing
        let cfg = json!({"groups": {"smart": ["tknet/b", "tknet/a"]}});
        let (names, missing) = offered_groups(&cfg["groups"], &models);
        assert_eq!(names, ["fast", "smart"]);
        assert_eq!(missing, ["fast"]);
        // an empty group is offered (it is a suggested name) but cannot be used; a group of
        // its own the person made is offered when it has members, and never suggested
        let cfg = json!({"groups": {"fast": [], "cheap": ["tknet/a"]}});
        let (names, missing) = offered_groups(&cfg["groups"], &models);
        assert_eq!(names, ["cheap", "fast", "smart"]);
        assert_eq!(missing, ["fast", "smart"]);
    }

    #[test]
    fn the_group_help_shows_the_lines_to_add_with_this_machine_s_model_ids() {
        let ids = vec!["tknet/a".to_string(), "tknet/b".to_string()];
        let zh = group_help("smart", &ids, true);
        assert!(zh.contains("模型组 \"smart\" 还没有配置"), "{zh}");
        assert!(!zh.contains("\\x20"), "no escape is left for the person to read: {zh}");
        assert!(zh.contains("\"smart\": [\"tknet/b\", \"tknet/a\"]"), "{zh}");
        assert!(zh.contains("\"fast\": [\"tknet/a\"]"), "{zh}");
        assert!(zh.contains("~/.tango/config.json") && zh.contains("/model smart"), "{zh}");
        let en = group_help("fast", &[], false);
        assert!(en.contains("\"fast\": [\"provider/model\"]"), "no model yet: a placeholder: {en}");
        assert!(en.contains("not built in"), "{en}");
        assert_eq!(
            group_missing_short("fast", true),
            "模型组 \"fast\" 还没有配置"
        );
    }

    /// A typo in a key would be sent as the credential: every request would fail with the
    /// provider's "invalid key", and the model would look broken rather than misconfigured.
    #[test]
    fn a_key_that_is_neither_a_variable_nor_a_key_is_refused_by_name() {
        assert!(reads_like_a_label("apikeyfan-max/claude-opus-5-5 apiKey"), "a model id with a word after it");
        assert!(reads_like_a_label("my key"), "a value with a space in it");
        assert!(!reads_like_a_label("sk-338f9a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f"), "a real key");
        assert!(!reads_like_a_label("k"), "a short placeholder is a key");
        assert!(!reads_like_a_label("APIKEY_FAN_API_KEY"), "an env-var name");
        assert!(!reads_like_a_label("ghp_abcDEF123"), "an opaque key");
    }

    /// The live `/models` answer of a keyed source wins over a `models.json` row with the same id
    /// **whole**: the user's own host, key and prices neither win nor backfill it. Only the
    /// built-in, price-checked preset fills the fields `/models` does not send.
    #[test]
    fn a_fetched_gateway_row_replaces_a_models_json_row_whole() {
        let presets = vec![json!({
            "id":"tkhub/claude-opus-5-5","provider":"tkhub",
            "contextWindow":1000000,"cost":{"input":9.0,"output":18.0}
        })];
        let base = vec![json!({
            "id":"tkhub/claude-opus-5-5","provider":"tkhub",
            "baseUrl":"https://other.example/v1","apiKey":"OTHER_KEY",
            "contextWindow":200000,"cost":{"input":3.46,"output":17.3},"billing":"quota"
        })];
        let catalog = vec![json!({
            "id":"tkhub/claude-opus-5-5","provider":"tkhub",
            "baseUrl":"https://hub.tknet.ai/v1","apiKey":"HUB_TKNET_API_KEY",
            "contextWindow":128000,"maxTokens":128000
        })];
        let user = vec![json!({"id":"tkhub/claude-opus-5-5","billing":"quota"})];
        let folded = fold_live_catalog(base, &presets, &user, &catalog);
        assert_eq!(folded.len(), 1, "the models.json row is replaced, not kept beside it");
        let row = &folded[0];
        assert_eq!(row["baseUrl"], "https://hub.tknet.ai/v1", "the fetched row's host wins");
        assert_eq!(row["apiKey"], "HUB_TKNET_API_KEY", "the fetched row's key wins");
        // the built-in checked numbers fill what /models does not send
        assert_eq!(row["contextWindow"], 1000000);
        assert_eq!(row["cost"]["input"], 9.0);
        assert_eq!(row["maxTokens"], 128000);
        assert_eq!(row["billing"], "quota", "the user's billing policy alone survives live replacement");
    }

    #[test]
    fn models_json_billing_is_loaded_and_invalid_values_are_named() {
        let _guard = crate::env_guard();
        let dir = std::env::temp_dir().join(format!("tango-billing-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &dir);
        let rows = json!([
            {"id":"test/free","provider":"test","apiKey":"k","billing":"free"},
            {"id":"test/quota","provider":"test","apiKey":"k","billing":"quota"},
            {"id":"test/paid","provider":"test","apiKey":"k","billing":"metered"},
            {"id":"test/default","provider":"test","apiKey":"k"}
        ]);
        std::fs::write(dir.join("models.json"), rows.to_string()).unwrap();
        let loaded = try_load_models().unwrap();
        let kind = |id: &str| {
            crate::modelutil::billing_kind(loaded.iter().find(|m| m["id"] == id).unwrap())
        };
        assert_eq!(kind("test/free"), crate::modelutil::BillingKind::Free);
        assert_eq!(kind("test/quota"), crate::modelutil::BillingKind::Quota);
        assert_eq!(kind("test/paid"), crate::modelutil::BillingKind::Metered);
        assert_eq!(kind("test/default"), crate::modelutil::BillingKind::Metered);
        std::fs::write(
            dir.join("models.json"),
            json!([{"id":"test/bad","apiKey":"my key","billing":"unlimited"}]).to_string(),
        )
        .unwrap();
        let err = try_load_models().unwrap_err();
        assert!(err.contains("billing must be one of"), "billing validation must precede the apiKey check: {err}");
        assert!(err.contains("test/bad"), "{err}");
        assert!(err.contains(&dir.join("models.json").to_string_lossy().to_string()), "{err}");
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_catalog_does_not_inherit_or_add_an_unspecified_billing() {
        let presets = vec![json!({"id":"tkhub/plan","provider":"tkhub","billing":"free"})];
        let base = vec![json!({"id":"tkhub/plan","provider":"tkhub","billing":"free"})];
        let user = vec![json!({"id":"tkhub/plan","provider":"tkhub","billing":null})];
        let catalog = vec![json!({"id":"tkhub/plan","provider":"tkhub"})];
        let folded = fold_live_catalog(base, &presets, &user, &catalog);
        assert!(folded[0].get("billing").is_none(), "neither preset billing nor a null user value becomes policy");
    }

    /// A `models.json` row is only shadowed when the fetched list names its id.
    #[test]
    fn a_models_json_row_the_live_list_does_not_name_stays_untouched() {
        let base = vec![
            json!({"id":"ruaara/qwen4-35b-a3b","provider":"ruaara","baseUrl":"https://l40s.ruaara.com/v1","apiKey":"L40S_API_KEY"}),
            json!({"id":"zhipu-plan/glm-5.4","provider":"zhipu-plan"}),
        ];
        let catalog = vec![json!({"id":"ruaara/deepseek-v4.1-flash","provider":"ruaara"})];
        let user = vec![
            json!({"id":"ruaara/qwen4-35b-a3b"}),
            json!({"id":"zhipu-plan/glm-5.4"}),
        ];
        let folded = fold_live_catalog(base, &[], &user, &catalog);
        let ids: Vec<&str> = folded.iter().filter_map(|m| m["id"].as_str()).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.contains(&"ruaara/deepseek-v4.1-flash"));
        let qwen = folded.iter().find(|m| m["id"] == "ruaara/qwen4-35b-a3b").unwrap();
        assert_eq!(qwen["baseUrl"], "https://l40s.ruaara.com/v1");
        assert_eq!(qwen["apiKey"], "L40S_API_KEY");
        assert!(folded.iter().any(|m| m["id"] == "zhipu-plan/glm-5.4"));
    }

    #[test]
    fn live_catalog_replaces_presets_and_keeps_their_price() {
        let presets = vec![
            json!({"id":"tknet/claude-sonnet-5-5","provider":"tknet","contextWindow":1000000,"cost":{"input":1.73,"output":8.65}}),
            json!({"id":"tknet/claude-fable-5-1","provider":"tknet","contextWindow":1000000}),
        ];
        let mut base = presets.clone();
        base.push(json!({"id":"zhipu-plan/glm-5.4","provider":"zhipu-plan"}));
        let catalog = vec![
            json!({"id":"tknet/claude-sonnet-5-5","provider":"tknet","contextWindow":128000}),
            json!({"id":"tknet/claude-haiku-5-5","provider":"tknet","contextWindow":128000}),
            json!({"id":"tkhub/gpt-6-sol","provider":"tkhub","contextWindow":128000}),
        ];
        let user = vec![json!({"id":"zhipu-plan/glm-5.4"})];
        let ids: Vec<String> = fold_live_catalog(base, &presets, &user, &catalog)
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            ids,
            vec![
                "tknet/claude-sonnet-5-5",
                "tknet/claude-haiku-5-5",
                "zhipu-plan/glm-5.4",
                "tkhub/gpt-6-sol"
            ]
        );
        let folded = fold_live_catalog(
            vec![
                json!({"id":"tknet/claude-sonnet-5-5","provider":"tknet","contextWindow":1000000,"cost":{"input":1.73,"output":8.65}}),
            ],
            &presets,
            &[],
            &catalog,
        );
        let sonnet = folded
            .iter()
            .find(|m| m["id"] == "tknet/claude-sonnet-5-5")
            .unwrap();
        assert_eq!(sonnet["contextWindow"], 1000000);
        assert_eq!(sonnet["cost"]["input"], 1.73);
        assert!(sonnet.get("billing").is_none());
        assert!(folded.iter().all(|m| m["id"] != "tknet/claude-fable-5-1"));
    }

    #[test]
    fn fuzzy_subsequence() {
        assert!(fuzzy_match("zhipu-plan/glm-5.4", "glm54"));
        assert!(fuzzy_match("apikeyfan/claude-opus-5-5", "claudeopus"));
        assert!(!fuzzy_match("zhipu-plan/glm-5.4", "glm55"));
        assert!(fuzzy_match("anything", ""));
    }
    #[test]
    fn pick_exact_fuzzy_ambiguous_unknown() {
        let models = vec![
            json!({"id":"zhipu-plan/glm-5.4","apiKey":"NOPE_A"}),
            json!({"id":"zhipu-plan/glm-5.4-air","apiKey":"NOPE_B"}),
            json!({"id":"mock/mock","apiKey":"NOPE_C"}),
        ];
        assert_eq!(
            pick_model(&models, &json!({}), Some("mock/mock")).unwrap()["id"],
            "mock/mock"
        );
        assert_eq!(
            pick_model(&models, &json!({}), Some("mock")).unwrap()["id"],
            "mock/mock"
        );
        assert!(pick_model(&models, &json!({}), Some("glm54"))
            .unwrap_err()
            .starts_with("ambiguous"));
        assert!(pick_model(&models, &json!({}), Some("zzz"))
            .unwrap_err()
            .starts_with("unknown model"));
        assert!(pick_model(&models, &json!({}), None)
            .unwrap_err()
            .contains("no model configured"));
    }
    #[test]
    fn a_group_name_is_the_chain_and_an_id_is_one_model() {
        let models = vec![
            json!({"id":"m/a","apiKey":"K"}),
            json!({"id":"m/b","apiKey":"K"}),
            json!({"id":"m/c","apiKey":"K"}),
        ];
        let cfg = json!({"groups":{"fast":["m/b","m/missing","m/c"]},"model":"fast"});
        assert_eq!(pick_model(&models, &cfg, None).unwrap()["id"], "m/b");
        let chain = session_chain(&cfg, &models, None, &json!({"id":"m/b"}));
        assert_eq!(
            chain.iter().map(|m| m["id"].as_str().unwrap()).collect::<Vec<_>>(),
            ["m/b", "m/c"]
        );
        let pinned = session_chain(&cfg, &models, Some("m/a"), &json!({"id":"m/a"}));
        assert_eq!(pinned.len(), 1);
        assert_eq!(pinned[0]["id"], "m/a");
        assert_eq!(session_group(&cfg, None).as_deref(), Some("fast"));
        assert_eq!(session_group(&cfg, Some("m/a")), None);
        let listed = model_chain(&json!(["m/c", "m/a"]), &models, &json!({})).unwrap();
        assert_eq!(listed[0]["id"], "m/c");
        assert!(model_chain(&json!(["fast"]), &models, &cfg["groups"]).is_err());
    }
    #[test]
    fn hub_only_fresh_install_fetches_before_selection() {
        use std::io::{Read, Write};
        let _guard = crate::env_guard();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let n = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..n]);
            assert!(request.starts_with("GET /v1/models "), "{request}");
            assert!(
                request.contains("authorization: Bearer hub-test-key")
                    || request.contains("Authorization: Bearer hub-test-key"),
                "{request}"
            );
            let body = r#"{"data":[{"id":"hub-only-model"}]}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let dir =
            std::env::temp_dir().join(format!("tango-gateway-bootstrap-rs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let names = [
            "TANGO_HOME",
            "TANGO_PRESETS",
            "TANGO_ENV_FROM_FILE",
            "TANGO_GATEWAYS_JSON",
            "HUB_TKNET_API_KEY",
            "TKNET_API_KEY",
            "HUB_RUAARA_API_KEY",
            "NO_PROXY",
            "no_proxy",
        ];
        let saved: Vec<_> = names
            .iter()
            .map(|n| ((*n).to_string(), std::env::var_os(n)))
            .collect();
        std::env::set_var("TANGO_HOME", &dir);
        std::env::set_var("TANGO_PRESETS", "off");
        std::env::remove_var("TANGO_ENV_FROM_FILE");
        std::env::set_var("TANGO_GATEWAYS_JSON", serde_json::to_string(&json!([{"id":"tkhub","label":"TokenHub","baseUrl":format!("http://{addr}/v1"),"keyEnv":"HUB_TKNET_API_KEY","site":"https://hub.tknet.ai"}])).unwrap());
        std::env::set_var("HUB_TKNET_API_KEY", "hub-test-key");
        std::env::remove_var("TKNET_API_KEY");
        std::env::remove_var("HUB_RUAARA_API_KEY");
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        std::env::set_var("no_proxy", "127.0.0.1,localhost");

        let (_, explicit) =
            pick_model_with_catalogs(&json!({}), Some("tkhub/hub-only-model")).unwrap();
        assert_eq!(explicit["id"], "tkhub/hub-only-model");
        let (_, automatic) = pick_model_with_catalogs(&json!({}), None).unwrap();
        assert_eq!(automatic["id"], "tkhub/hub-only-model");
        server.join().unwrap();

        for (name, value) in saved {
            match value {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_load_merge_round_trip() {
        let _guard = crate::env_guard();
        let dir = std::env::temp_dir().join(format!("tango-config-rs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &dir);
        save_config(&json!({"model":"a/b","theme":"dark"})).unwrap();
        save_config(&json!({"theme":"light"})).unwrap();
        let cfg = load_config();
        assert_eq!(cfg["model"], "a/b");
        assert_eq!(cfg["theme"], "light");
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Read-modify-write config.json: `f` edits the on-disk object (removing a key deletes it, the
/// way TS `{...disk, key: undefined}` drops it).
pub fn update_config(f: impl FnOnce(&mut Map<String, Value>)) -> std::io::Result<Value> {
    let dir = tango_dir();
    std::fs::create_dir_all(&dir)?;
    let path = config_path();
    let mut m = match load_config() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    f(&mut m);
    let v = Value::Object(m);
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(&v).unwrap() + "\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    rename_retry(&tmp, &path)?;
    Ok(v)
}

#[cfg(test)]
mod local_model_tests {
    use super::*;

    #[test]
    fn local_models_file_is_read_directly_and_leniently() {
        let _guard = crate::env_guard();
        let dir = std::env::temp_dir().join(format!("tango-local-models-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &dir);
        // missing file: no local models, no error
        assert!(local_models_from(&crate::paths::local_models_path()).is_empty());
        let rows = serde_json::json!([
            {"id":"local/qwen3-32b","provider":"local","platform":"Local","model":"qwen3-32b",
             "api":"openai-completions","baseUrl":"http://192.168.1.20:11434/v1","apiKey":"local",
             "contextWindow":128000,"cost":{"input":0,"output":0}},
            {"id":"other/bad","model":"x","baseUrl":"http://x/v1"},
            {"id":"local/no-base","model":"x"},
            {"id":"local/qwen3-32b","model":"dup","baseUrl":"http://192.168.1.21:8000/v1"}
        ]);
        std::fs::write(dir.join("local-models.json"), rows.to_string()).unwrap();
        let loaded = load_models();
        let local: Vec<&Value> = loaded
            .iter()
            .filter(|m| m["id"].as_str().is_some_and(|id| id.starts_with("local/")))
            .collect();
        assert_eq!(local.len(), 1, "bad rows and duplicates dropped: {local:?}");
        assert_eq!(local[0]["baseUrl"], "http://192.168.1.20:11434/v1");
        // a models.json row with the same id wins; the local file still is not edited
        std::fs::write(
            dir.join("models.json"),
            serde_json::json!([{"id":"local/qwen3-32b","provider":"local","model":"mine",
                "api":"openai-completions","baseUrl":"http://10.0.0.5:8000/v1","apiKey":"local"}])
            .to_string(),
        )
        .unwrap();
        let loaded = load_models();
        let hits: Vec<&Value> = loaded
            .iter()
            .filter(|m| m["id"] == "local/qwen3-32b")
            .collect();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["model"], "mine");
        // malformed JSON counts as none, never an error
        std::fs::write(dir.join("local-models.json"), "{not json").unwrap();
        assert!(local_models_from(&crate::paths::local_models_path()).is_empty());
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
