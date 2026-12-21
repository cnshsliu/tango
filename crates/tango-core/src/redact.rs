//! redact.ts ported: collect the secrets tango can name (env file, webhook, MCP creds, literal
//! model keys, credential-named env vars) and replace whole values in tool output. The cached
//! knownSecrets()/redactContent() host wiring lands with M5 serve.
use serde_json::Value;

pub const MIN_SECRET_LENGTH: usize = 16;

const SECRET_NAME: &str = r"(?i)(^|_)(API_?KEY|TOKEN|SECRET|PASS(WORD|WD)?|CREDENTIALS?|WEBHOOK|PAT|ACCESS_KEY|PRIVATE_KEY)(_|$)";
const ENV_NAME: &str = r"^[A-Z][A-Z0-9_]*$";

#[derive(Clone, Debug, PartialEq)]
pub struct Secret {
    pub name: String,
    pub value: String,
}

/// Longest value first; 16+ chars; whitespace-split; not `${VAR}`, not paths.
pub fn collect_secrets(src: &Value) -> Vec<Secret> {
    let mut by_value: Vec<(String, String)> = Vec::new();
    let mut add = |value: Option<&Value>, name: String| {
        let Some(Value::String(v)) = value else {
            return;
        };
        for part in v.trim().split_whitespace() {
            if part.encode_utf16().count() < MIN_SECRET_LENGTH
                || part.starts_with("${")
                || part.starts_with('/')
                || part.starts_with('~')
            {
                continue;
            }
            if !by_value.iter().any(|(val, _)| val == part) {
                by_value.push((part.to_string(), name.clone()));
            }
        }
    };
    for (name, value) in crate::env_file::parse_env_file(src["envFile"].as_str().unwrap_or("")) {
        add(Some(&Value::String(value)), name);
    }
    if let Some(w) = src["config"]["feishuWebhook"].as_str() {
        if !w.is_empty() {
            add(Some(&Value::String(w.to_string())), "FEISHU_WEBHOOK".into());
        }
    }
    if let Some(servers) = src["config"]["mcpServers"].as_object() {
        for (server, spec) in servers {
            for field in ["env", "headers"] {
                if let Some(m) = spec[field].as_object() {
                    for (k, v) in m {
                        add(Some(v), format!("mcp {server} {k}"));
                    }
                }
            }
        }
    }
    if let Some(models) = src["models"].as_array() {
        for m in models {
            if let Some(k) = m["apiKey"].as_str() {
                if !k.is_empty() && !regex::Regex::new(ENV_NAME).unwrap().is_match(k) {
                    add(
                        Some(&Value::String(k.to_string())),
                        format!("{} apiKey", m["id"].as_str().unwrap_or("")),
                    );
                }
            }
        }
    }
    if let Some(env) = src["env"].as_object() {
        let re = regex::Regex::new(SECRET_NAME).unwrap();
        for (name, value) in env {
            if re.is_match(name) {
                add(Some(value), name.clone());
            }
        }
    }
    by_value.sort_by(|a, b| b.0.encode_utf16().count().cmp(&a.0.encode_utf16().count()));
    by_value
        .into_iter()
        .map(|(value, name)| Secret { name, value })
        .collect()
}

/// Replace each secret (and its JSON-escaped form) with `[REDACTED <name>]`.
pub fn redact_text(text: &str, secrets: &[Secret]) -> String {
    let mut out = text.to_string();
    for s in secrets {
        let escaped = serde_json::to_string(&s.value).unwrap();
        let escaped = &escaped[1..escaped.len() - 1];
        let mut forms = vec![s.value.clone()];
        if escaped != s.value {
            forms.push(escaped.to_string());
        }
        let mut next = out.clone();
        for form in forms {
            if next.contains(&form) {
                next = next
                    .split(&form)
                    .collect::<Vec<_>>()
                    .join(&format!("[REDACTED {}]", s.name));
            }
        }
        out = next;
    }
    out
}

pub fn secrets_to_json(secrets: &[Secret]) -> Value {
    Value::Array(
        secrets
            .iter()
            .map(|s| serde_json::json!({"name": s.name, "value": s.value}))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn collects_and_orders() {
        let src = json!({
            "envFile": "A=short\nB=aaaaaaaaaaaaaaaaaaaa\nC=bbbbbbbbbbbbbbbbbbbbbbbb\n",
            "env": {"MY_TOKEN": "cccccccccccccccccccc", "SSH_KEY_PATH": "/home/x/.ssh/id_rsa"},
            "models": [{"id": "m", "apiKey": "ENV_VAR_NAME"}, {"id": "n", "apiKey": "dddddddddddddddddddddd"}]
        });
        let s = collect_secrets(&src);
        assert_eq!(s[0].value.len(), 24);
        assert!(s.iter().all(|x| x.value.len() >= 16));
        assert!(!s.iter().any(|x| x.name == "SSH_KEY_PATH"));
        assert!(!s.iter().any(|x| x.name == "m apiKey"));
    }
    #[test]
    fn redacts_json_form() {
        let s = vec![Secret {
            name: "K".into(),
            value: "ab\"cd\\efghijklmnop".into(),
        }];
        let text = format!(
            "plain {} json {}",
            s[0].value,
            serde_json::to_string(&s[0].value).unwrap()
        );
        let out = redact_text(&text, &s);
        assert!(!out.contains(&s[0].value));
        assert!(out.contains("[REDACTED K]"));
    }
}

/// knownSecrets without the cache: what tool output is scrubbed of right now.
pub fn known_secrets() -> Vec<Secret> {
    let cfg = crate::config::load_config();
    if cfg["redactSecrets"] == Value::Bool(false) {
        return vec![];
    }
    let mut env_file =
        std::fs::read_to_string(crate::paths::tango_dir().join("env")).unwrap_or_default();
    if let Some(project) = crate::env_file::project_env_file_path() {
        if let Ok(text) = std::fs::read_to_string(project) {
            env_file.push('\n');
            env_file.push_str(&text);
        }
    }
    let env: serde_json::Map<String, Value> = std::env::vars()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    collect_secrets(
        &serde_json::json!({ "envFile": env_file, "config": cfg, "models": crate::config::load_models(), "env": env }),
    )
}
