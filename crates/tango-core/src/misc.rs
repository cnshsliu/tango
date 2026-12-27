//! Small host modules: cwds.ts, images.ts, launch-dir.ts, goal.ts, mcp-catalog.ts, checkpoint gate.
use serde_json::{json, Value};
use std::path::Path;

// ---------- cwds.ts ----------
const CWDS_MAX: usize = 30;

fn cwds_file() -> std::path::PathBuf {
    crate::paths::tango_dir().join("cwds.json")
}

fn canon(dir: &str) -> Option<String> {
    if dir.is_empty() || !Path::new(dir).exists() {
        return None;
    }
    std::fs::canonicalize(dir)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

fn read_cwds() -> Vec<String> {
    let Ok(t) = std::fs::read_to_string(cwds_file()) else {
        return vec![];
    };
    match serde_json::from_str::<Value>(&t) {
        Ok(Value::Array(a)) => a
            .into_iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect(),
        _ => vec![],
    }
}

pub fn remember_cwd(dir: &str) {
    let Some(abs) = canon(dir) else { return };
    let mut next = vec![abs.clone()];
    next.extend(read_cwds().into_iter().filter(|p| *p != abs));
    next.truncate(CWDS_MAX);
    let _ = std::fs::create_dir_all(crate::paths::tango_dir());
    let _ = std::fs::write(cwds_file(), crate::worktrees::pretty(&json!(next)) + "\n");
}

pub fn list_cwds(extra: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for d in read_cwds().iter().chain(extra.iter()) {
        if let Some(abs) = canon(d) {
            if !out.contains(&abs) {
                out.push(abs);
            }
        }
    }
    out
}

// ---------- images.ts ----------
pub const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

pub fn image_mime_for(path: &str) -> Option<&'static str> {
    let dot = path.rfind('.')?;
    match path[dot..].to_lowercase().as_str() {
        ".png" => Some("image/png"),
        ".jpg" | ".jpeg" => Some("image/jpeg"),
        ".gif" => Some("image/gif"),
        ".webp" => Some("image/webp"),
        _ => None,
    }
}

/// loadImages: paths resolve against cwd; the first bad one is a friendly (Chinese) error.
pub fn load_images(paths: &[String], cwd: &str) -> Result<Vec<Value>, String> {
    use crate::tools::base64_encode::Encode;
    let mut blocks = Vec::new();
    for raw in paths {
        let p = crate::jsstr::js_resolve(cwd, raw);
        let ps = p.to_string_lossy().into_owned();
        let Some(mime) = image_mime_for(&ps) else {
            return Err(format!(
                "不支持的图片格式：{raw}（支持 png / jpg / jpeg / gif / webp）"
            ));
        };
        let meta = std::fs::metadata(&p).ok().filter(|m| m.is_file());
        let Some(meta) = meta else {
            return Err(format!("图片不存在或不是文件：{raw}"));
        };
        if meta.len() > MAX_IMAGE_BYTES {
            return Err(format!(
                "图片过大：{raw}（{:.1}MB，上限 {}MB）",
                meta.len() as f64 / 1024.0 / 1024.0,
                MAX_IMAGE_BYTES / 1024 / 1024
            ));
        }
        let data = std::fs::read(&p)
            .map_err(|e| e.to_string())?
            .encode_base64();
        blocks.push(json!({ "type": "image", "mimeType": mime, "data": data, "path": ps }));
    }
    Ok(blocks)
}

// ---------- launch-dir.ts ----------
/// Launched in a deleted directory: move to home, return the notice's first half.
pub fn rescue_launch_dir(lang: &str) -> Option<&'static str> {
    let gone = std::env::current_dir().map(|d| !d.exists()).unwrap_or(true);
    if !gone {
        return None;
    }
    let _ = std::env::set_current_dir(crate::paths::home_dir());
    Some(if lang == "zh" {
        "⚠ tango 是在一个已不存在的目录里启动的（比如终端还停在已删除的 worktree 里）"
    } else {
        "⚠ tango was started in a directory that no longer exists (e.g. the terminal still sits in a removed worktree)"
    })
}

// ---------- checkpoint.ts (gate; the event wiring lives with serve) ----------
pub fn checkpoint_enabled(cfg: &Value) -> bool {
    cfg["checkpoint"] != "off"
}

// ---------- mcp-catalog.ts ----------
pub fn mcp_catalog() -> Value {
    json!([
        { "id": "context7", "name": "Context7", "description": "Up-to-date library documentation and version-specific code examples", "auth": "none", "spec": { "url": "https://mcp.context7.com/mcp" }, "docs": "https://github.com/upstash/context7" },
        { "id": "deepwiki", "name": "DeepWiki", "description": "Ask questions about open-source repositories on GitHub", "auth": "none", "spec": { "url": "https://mcp.deepwiki.com/mcp" }, "docs": "https://deepwiki.com" },
        { "id": "github", "name": "GitHub", "description": "Repos, issues, pull requests, Actions, code security (official remote server)", "auth": "a GitHub PAT in the environment: export GITHUB_PAT=…", "spec": { "url": "https://api.githubcopilot.com/mcp/", "headers": { "Authorization": "Bearer ${GITHUB_PAT}" } }, "docs": "https://github.com/github/github-mcp-server" },
        { "id": "sentry", "name": "Sentry", "description": "Issues, events and stack traces of your Sentry projects", "auth": "a Sentry access token in the environment: export SENTRY_ACCESS_TOKEN=…", "spec": { "url": "https://mcp.sentry.dev/mcp", "headers": { "Authorization": "Bearer ${SENTRY_ACCESS_TOKEN}" } }, "docs": "https://docs.sentry.io/product/sentry-mcp/" }
    ])
}

// ---------- goal.ts ----------
/// True only for an explicit, non-negated "yes/done" verdict at the start of the answer.
pub fn goal_achieved(ans: &str) -> bool {
    static NEG: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static YES: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    // JS \b is ASCII-only: (?-u:\b) keeps 中文 next to NO from counting as a word character
    let neg = NEG.get_or_init(|| regex::Regex::new(r"(?i)(?-u:\b)NO(?-u:\b)|(?-u:\b)NOT(?-u:\b)|否|尚未|未完成|没有|还没|未能|无法|not yet|not done|incomplete").unwrap());
    let yes = YES.get_or_init(|| {
        regex::Regex::new(r"(?i)^(YES|DONE)(?-u:\b)|^(是|已达成|已完成|达成|目标完成|目标已达成)")
            .unwrap()
    });
    let s = crate::jsstr::trim(ans);
    !s.is_empty() && !neg.is_match(s) && yes.is_match(s)
}

pub fn goal_prompt(text: &str) -> String {
    format!("继续推进目标：{text}。全程 autopilot：不要停下来询问或等待确认，一直做到目标达成；完成后明确说明。")
}

/// The done-check's verdicts beyond YES/NO. BLOCKED: everything left waits on an external
/// condition (an authorization, a credential, missing real data, a human input) and no
/// executable step can advance it — the goal pauses instead of spinning. STALLED: the last
/// rounds only repeated the same read-only lookups or rephrased one conclusion — no real
/// progress either, so the unlimited-round autopilot cannot idle forever.
pub fn goal_blocked(ans: &str) -> bool {
    let s = crate::jsstr::trim(ans);
    s.to_ascii_uppercase().starts_with("BLOCKED") || s.starts_with("阻塞")
}

pub fn goal_stalled(ans: &str) -> bool {
    let s = crate::jsstr::trim(ans);
    s.to_ascii_uppercase().starts_with("STALLED") || s.starts_with("停滞")
}
