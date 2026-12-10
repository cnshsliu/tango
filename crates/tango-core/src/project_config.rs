//! project-config.ts ported: layer merge (scalars win, lists union, maps merge), trust-gated
//! stripping, trust store and project roots. JSON syntax error wording is the parser's own
//! (Node vs serde), so parity pins structure, not that runtime-generated sentence.
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

pub const GLOBAL_ONLY: &[&str] = &["feishuWebhook"];
pub const NEEDS_TRUST: &[&str] = &["hooks", "permissions", "mcpServers", "extraDirs"];
const LEGACY_HOOKS: &[&str] = &["beforeTool", "afterTool"];

fn union(a: Option<&Value>, b: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(Value::Array(arr)) = a {
        for v in arr {
            let s = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    for s in b {
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

fn strings(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| match x {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect(),
        _ => vec![],
    }
}

/// Fold `layer` over `base`: nearer scalars win, lists add up, maps merge by key.
pub fn merge_layer(base: &Value, layer: &Value, layer_root: Option<&str>) -> Value {
    let mut out = base.as_object().cloned().unwrap_or_default();
    let Some(l) = layer.as_object() else {
        return Value::Object(out);
    };
    for (k, v) in l {
        if v.is_null() {
            continue;
        }
        match k.as_str() {
            "permissions" => {
                let allow = union(
                    base.get("permissions").and_then(|p| p.get("allow")),
                    strings(v.get("allow")),
                );
                out.insert("permissions".into(), json!({"allow": allow}));
            }
            "extraDirs" => {
                let dirs: Vec<String> = strings(Some(v))
                    .into_iter()
                    .map(|d| match layer_root {
                        Some(r) if !Path::new(&d).is_absolute() => {
                            Path::new(r).join(&d).to_string_lossy().into_owned()
                        }
                        _ => d,
                    })
                    .collect();
                let merged = union(base.get("extraDirs"), dirs);
                out.insert("extraDirs".into(), json!(merged));
            }
            "hooks" => {
                let mut merged = base
                    .get("hooks")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                if let Some(ev) = v.as_object() {
                    for (name, list) in ev {
                        let prev = merged.get(name);
                        let val = match (prev.and_then(Value::as_array), list.as_array()) {
                            (Some(p), Some(l)) => {
                                Value::Array(p.iter().chain(l.iter()).cloned().collect())
                            }
                            _ => list.clone(),
                        };
                        merged.insert(name.clone(), val);
                    }
                }
                out.insert("hooks".into(), Value::Object(merged));
            }
            "mcpServers" | "keys" | "roles" | "groups" => {
                let mut merged = base
                    .get(k)
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                if let Some(m) = v.as_object() {
                    for (mk, mv) in m {
                        merged.insert(mk.clone(), mv.clone());
                    }
                }
                out.insert(k.clone(), Value::Object(merged));
            }
            _ => {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    Value::Object(out)
}

/// Drop keys a project layer may not set (always) or may not set yet (until trusted).
pub fn strip(cfg: &Value, trusted: bool) -> (Value, Vec<String>, Vec<(String, &'static str)>) {
    let mut kept = cfg.as_object().cloned().unwrap_or_default();
    let mut gated: Vec<String> = Vec::new();
    let mut ignored: Vec<(String, &'static str)> = Vec::new();
    for k in GLOBAL_ONLY {
        if kept.contains_key(*k) {
            kept.remove(*k);
            ignored.push((k.to_string(), "global-only"));
        }
    }
    if let Some(hooks) = kept.get_mut("hooks") {
        if let Some(h) = hooks.as_object_mut() {
            for k in LEGACY_HOOKS {
                if h.contains_key(*k) {
                    h.remove(*k);
                    ignored.push((format!("hooks.{k}"), "global-only"));
                }
            }
        }
    }
    for k in NEEDS_TRUST {
        if !kept.contains_key(*k) {
            continue;
        }
        gated.push(k.to_string());
        if !trusted {
            kept.remove(*k);
            ignored.push((k.to_string(), "untrusted"));
        }
    }
    (Value::Object(kept), gated, ignored)
}

/// One layer file as-is: {} when missing, {error} when not a JSON object / invalid JSON.
pub fn read_layer(path: &str) -> Value {
    if !Path::new(path).exists() {
        return json!({});
    }
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => return json!({"error": format!("invalid JSON — {e}")}),
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(v) if v.is_object() => json!({"cfg": v}),
        Ok(_) => json!({"error": "not a JSON object"}),
        Err(e) => json!({"error": format!("invalid JSON — {e}")}),
    }
}

fn tango_dir() -> PathBuf {
    crate::paths::tango_dir()
}

fn trust_file() -> PathBuf {
    tango_dir().join("trusted.json")
}

fn read_trust() -> Map<String, Value> {
    std::fs::read_to_string(trust_file())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

pub fn trust_of(local_root: &str) -> Option<bool> {
    read_trust()
        .get(local_root)
        .and_then(|e| e.get("trusted"))
        .and_then(Value::as_bool)
}

pub fn set_trust(local_root: &str, trusted: bool) {
    let mut all = read_trust();
    all.insert(
        local_root.to_string(),
        json!({"trusted": trusted, "at": crate::session::iso_of(std::time::SystemTime::now())}),
    );
    let _ = std::fs::create_dir_all(tango_dir());
    let _ = std::fs::write(
        trust_file(),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&Value::Object(all)).unwrap()
        ),
    );
}

fn git(cwd: &str, args: &[&str]) -> String {
    std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn real(p: &str) -> String {
    std::fs::canonicalize(p)
        .map(|x| x.to_string_lossy().into_owned())
        .unwrap_or_else(|_| p.to_string())
}

/// The project around cwd: shared file at the git toplevel, personal file at the main checkout.
pub fn project_roots(cwd: &str) -> Option<(String, String)> {
    let top = git(cwd, &["rev-parse", "--show-toplevel"]);
    let root = real(if top.is_empty() { cwd } else { &top });
    let common = if top.is_empty() {
        String::new()
    } else {
        git(
            cwd,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
    };
    let local_root = if common.is_empty() {
        root.clone()
    } else {
        real(
            &Path::new(&common)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| common.clone()),
        )
    };
    let global = real(&tango_dir().to_string_lossy());
    if real(&Path::new(&root).join(".tango").to_string_lossy()) == global
        || real(&Path::new(&local_root).join(".tango").to_string_lossy()) == global
    {
        return None;
    }
    Some((root, local_root))
}

const SCOPE_LABEL: &[(&str, &str)] = &[("global", "全局"), ("project", "项目"), ("local", "个人")];

/// "配置：全局 ✓ · 项目 ✓（忽略 …） · 信任 是" — sources is [{scope,exists,error,ignored:[{key}]}].
pub fn describe_sources(sources: &[Value], project: Option<&Value>) -> String {
    let mut parts: Vec<String> = Vec::new();
    for s in sources {
        let scope = s["scope"].as_str().unwrap_or("");
        let label = SCOPE_LABEL
            .iter()
            .find(|(k, _)| *k == scope)
            .map(|(_, v)| *v)
            .unwrap_or(scope);
        let mark = if let Some(e) = s["error"].as_str() {
            format!("✗ {e}")
        } else if s["exists"].as_bool().unwrap_or(false) {
            "✓".to_string()
        } else {
            "—".to_string()
        };
        let ignored: Vec<String> = s["ignored"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|i| i["key"].as_str().unwrap_or("").to_string())
                    .collect()
            })
            .unwrap_or_default();
        let dropped = if ignored.is_empty() {
            String::new()
        } else {
            format!("（忽略 {}）", ignored.join(", "))
        };
        parts.push(format!("{label} {mark}{dropped}"));
    }
    if let Some(p) = project {
        let t = p.get("trusted");
        let gated = p["gated"]
            .as_array()
            .map(|a| !a.is_empty())
            .unwrap_or(false);
        let word = match t.and_then(Value::as_bool) {
            Some(true) => "是",
            Some(false) => "否",
            None => {
                if gated {
                    "待确认"
                } else {
                    "—"
                }
            }
        };
        parts.push(format!("信任 {word}"));
    }
    format!("配置：{}", parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn merge_unions_and_maps() {
        let base = json!({"permissions":{"allow":["a"]},"extraDirs":["/x"],"hooks":{"Stop":[{"command":"a"}]},"roles":{"main":"m"},"model":"b"});
        let layer = json!({"permissions":{"allow":["a","b"]},"extraDirs":["rel"],"hooks":{"Stop":[{"command":"b"}],"PreToolUse":[{"command":"c"}]},"roles":{"sub":"s"},"model":"l"});
        let out = merge_layer(&base, &layer, Some("/proj"));
        assert_eq!(out["permissions"]["allow"], json!(["a", "b"]));
        // a relative extra directory joins the project root with the host's separator
        let dirs: Vec<String> = out["extraDirs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap_or("").replace('\\', "/"))
            .collect();
        assert_eq!(json!(dirs), json!(["/x", "/proj/rel"]));
        assert_eq!(out["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(out["roles"], json!({"main":"m","sub":"s"}));
        assert_eq!(out["model"], json!("l"));
    }
    #[test]
    fn strip_gates() {
        let cfg = json!({"feishuWebhook":"x","hooks":{"beforeTool":[],"Stop":[]},"permissions":{"allow":[]},"model":"m"});
        let (kept, gated, ignored) = strip(&cfg, false);
        assert!(kept.get("feishuWebhook").is_none());
        assert!(kept.get("hooks").is_none());
        assert!(kept.get("permissions").is_none());
        assert_eq!(kept["model"], json!("m"));
        assert_eq!(gated, vec!["hooks", "permissions"]);
        assert!(ignored
            .iter()
            .any(|(k, w)| k == "hooks.beforeTool" && *w == "global-only"));
        let (kept2, _, _) = strip(&cfg, true);
        assert!(kept2["hooks"].get("Stop").is_some());
        assert!(kept2["hooks"].get("beforeTool").is_none());
    }
}

/// resolveConfig: the effective config for `cwd` plus its sources and project info.
/// Returns (config, sources [{scope,path,exists,ignored:[{key,why}],error?}], project?).
pub fn resolve_config(cwd: &str) -> (Value, Vec<Value>, Option<Value>) {
    let global = crate::config::load_config();
    let gpath = tango_dir().join("config.json");
    let mut sources = vec![
        json!({"scope": "global", "path": gpath.to_string_lossy(), "exists": gpath.exists(), "ignored": []}),
    ];
    let Some((root, local_root)) = project_roots(cwd) else {
        return (global, sources, None);
    };
    let trusted = trust_of(&local_root);
    let tracked = std::process::Command::new("git")
        .args(["ls-files", "--error-unmatch", ".tango/config.local.json"])
        .current_dir(&local_root)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    let mut config = global;
    let mut gated: Vec<String> = Vec::new();
    let layers = [
        (
            "project",
            Path::new(&root).join(".tango").join("config.json"),
            root.clone(),
            true,
        ),
        (
            "local",
            Path::new(&local_root)
                .join(".tango")
                .join("config.local.json"),
            local_root.clone(),
            tracked,
        ),
    ];
    for (scope, path, layer_root, needs_trust) in layers {
        let p = path.to_string_lossy().into_owned();
        let mut src = json!({"scope": scope, "path": p, "exists": path.exists(), "ignored": []});
        let layer = read_layer(&p);
        if let Some(e) = layer.get("error") {
            src["error"] = e.clone();
        }
        if let Some(cfg) = layer.get("cfg") {
            let (kept, g, ignored) = strip(cfg, !needs_trust || trusted == Some(true));
            src["ignored"] = Value::Array(
                ignored
                    .into_iter()
                    .map(|(k, why)| json!({"key": k, "why": why}))
                    .collect(),
            );
            if needs_trust {
                for k in g {
                    if !gated.contains(&k) {
                        gated.push(k);
                    }
                }
            }
            config = merge_layer(&config, &kept, Some(&layer_root));
        }
        sources.push(src);
    }
    let mut project = json!({"root": root, "localRoot": local_root});
    if let Some(t) = trusted {
        project["trusted"] = json!(t);
    }
    project["gated"] = json!(gated);
    project["needsTrust"] = json!(trusted.is_none() && !gated.is_empty());
    (config, sources, Some(project))
}

pub fn project_file(root: &str) -> String {
    Path::new(root)
        .join(".tango")
        .join("config.json")
        .to_string_lossy()
        .into_owned()
}
pub fn local_file(local_root: &str) -> String {
    Path::new(local_root)
        .join(".tango")
        .join("config.local.json")
        .to_string_lossy()
        .into_owned()
}

/// Keep the personal file out of commits: append it to the repo's .git/info/exclude once.
fn exclude_local_file(local_root: &str) {
    let common = git(
        local_root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    if common.is_empty() {
        return;
    }
    let ignored = std::process::Command::new("git")
        .args(["check-ignore", "-q", ".tango/config.local.json"])
        .current_dir(local_root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ignored {
        return;
    }
    let exclude = Path::new(&common).join("info").join("exclude");
    let _ = std::fs::create_dir_all(exclude.parent().unwrap());
    let prev = std::fs::read_to_string(&exclude).unwrap_or_default();
    let sep = if !prev.is_empty() && !prev.ends_with('\n') {
        "\n"
    } else {
        ""
    };
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&exclude)
    {
        let _ = write!(
            f,
            "{sep}# tango personal project config\n/.tango/config.local.json\n"
        );
    }
}

/// Read-modify-write the project's personal file; returns its path.
pub fn update_local_config(
    local_root: &str,
    f: impl FnOnce(Value) -> Value,
) -> Result<String, String> {
    let path = local_file(local_root);
    let l = read_layer(&path);
    if let Some(e) = l["error"].as_str() {
        return Err(format!("{path}: {e}"));
    }
    let cur = if l["cfg"].is_object() {
        l["cfg"].clone()
    } else {
        json!({})
    };
    let _ = std::fs::create_dir_all(Path::new(&path).parent().unwrap());
    std::fs::write(&path, serde_json::to_string_pretty(&f(cur)).unwrap() + "\n")
        .map_err(|e| e.to_string())?;
    exclude_local_file(local_root);
    Ok(path)
}
