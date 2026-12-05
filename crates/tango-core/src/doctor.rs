//! Port of src/core/doctor.ts: the /doctor and `tango doctor` checks. Read-only apart from a
//! scratch dir under sessions/. Never prints a secret. Two lines differ from TS by design: the
//! runtime ("native" instead of "node vX") and proxy (ureq honours env proxies itself).
use serde_json::{json, Value};
use std::path::Path;

const SNAPSHOTS_OVER: u64 = 5 * 1024 * 1024 * 1024;

pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

impl Check {
    pub fn to_json(&self) -> Value {
        json!({ "name": self.name, "ok": self.ok, "detail": self.detail })
    }
}

/// `model` is a resolved spec, or `{id, problem}` when none could be chosen.
pub fn run_doctor(cwd: &str, model: &Value, config: &Value) -> Vec<Check> {
    let mut checks = Vec::new();
    let mut add = |name: &str, ok: bool, detail: String| checks.push(Check { name: name.into(), ok, detail });

    let git_ok = Path::new(cwd).join(".git").exists();
    let is_home = std::fs::canonicalize(cwd).ok().zip(std::fs::canonicalize(crate::paths::home_dir()).ok()).map(|(a, b)| a == b).unwrap_or(false)
        || Path::new(cwd) == crate::paths::home_dir();
    add("git", git_ok, if git_ok {
        "repo detected — time travel checkpoints active".into()
    } else if is_home {
        "home directory, not a git repo — tar snapshots skipped (every project at once is not a workspace)".into()
    } else {
        "not a git repo — tar fallback snapshots (deps and caches excluded)".into()
    });

    let sd = crate::paths::sessions_dir();
    let writable = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(&sd)?;
        let d = sd.join(format!("doctor-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)));
        std::fs::create_dir(&d)?;
        std::fs::remove_dir_all(&d)
    })()
    .is_ok();
    add("TANGO_HOME writable", writable, String::new());
    add("sessions dir", writable, sd.to_string_lossy().into_owned());

    let snap = crate::paths::tango_dir().join("snapshots");
    let usage = crate::git_snapshot::snapshot_inventory(&snap);
    let bytes: u64 = usage.iter().map(|s| s.bytes).sum();
    let n = usage.len();
    add("snapshots", bytes <= SNAPSHOTS_OVER, if !snap.exists() {
        "none yet".into()
    } else {
        format!("{} · {n} session{}{} · {}", crate::git_snapshot::fmt_bytes(bytes), if n == 1 { "" } else { "s" }, if bytes > SNAPSHOTS_OVER { " · over 5G, /snapshot prune" } else { "" }, snap.to_string_lossy())
    });

    let id = model["id"].as_str().unwrap_or("");
    if let Some(p) = model.get("problem").and_then(|p| p.as_str()) {
        add("model key", false, format!("{id}: {p}"));
    } else {
        match crate::config::key_problem(model) {
            Some(issue) => {
                let pre = format!("{id}: ");
                let why = issue.strip_prefix(&pre).unwrap_or(&issue);
                add("model key", false, format!("{id}: no api key configured ({why})"));
            }
            None => add("model key", true, format!("{id} ready")),
        }
    }

    add("proxy", true, crate::net::proxy_status());
    add("runtime", true, format!("native tango-core {}", env!("CARGO_PKG_VERSION")));

    let red_off = config["redactSecrets"] == Value::Bool(false);
    let watched = if red_off { 0 } else { crate::redact::known_secrets().len() };
    add("secret redaction", !red_off, if red_off { "off (redactSecrets: false)".into() } else { format!("{watched} value{} watched", if watched == 1 { "" } else { "s" }) });
    let lsp_off = config["lspDiagnostics"] == Value::Bool(false);
    add("lsp diagnostics", !lsp_off, if lsp_off { "off (lspDiagnostics: false)".into() } else { "on · after each edit of a file whose server is installed".into() });

    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0);
    let ps = crate::remote_presets::presets_status(now, config);
    let url = ps["url"].as_str().unwrap_or("");
    let err = ps["error"].as_str().map(String::from).or_else(|| ps.get("error").filter(|e| !e.is_null()).map(|e| e.to_string()));
    let detail = if ps["enabled"] != true {
        "off (remotePresets: false or TANGO_PRESETS=off) — built-ins and models.json only".to_string()
    } else if ps["source"] == "remote" {
        format!("{url} · fetched {}h ago{}", js_num(&ps["ageHours"]), err.as_ref().map(|e| format!(" · last fetch failed: {e}")).unwrap_or_default())
    } else if let Some(e) = &err {
        format!("fetch failed: {e} — built-ins only ({url})")
    } else {
        format!("not fetched yet — built-ins only ({url})")
    };
    add("remote presets", err.is_none(), detail);

    for def in crate::lsp::SERVERS {
        let found = crate::lsp::resolve_command(def, cwd);
        let detail = match (&found, crate::lsp::install_command(def)) {
            (Some((cmd, _)), _) => cmd.clone(),
            (None, Some(how)) => format!("not installed · {how}"),
            (None, None) => format!("not installed · needs {}", def.install.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(" or ")),
        };
        add(&format!("lsp {}", def.language), found.is_some(), detail);
    }
    checks
}

/// String(n) for a JSON number: integers without ".0".
fn js_num(v: &Value) -> String {
    match v.as_f64() {
        Some(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", f as i64),
        Some(f) => format!("{f}"),
        None => "NaN".into(),
    }
}

/// One line per check, ✓ or ✗, then the detail.
pub fn format_doctor(checks: &[Check]) -> String {
    checks.iter().map(|c| format!("{} {}{}", if c.ok { "✓" } else { "✗" }, c.name, if c.detail.is_empty() { String::new() } else { format!("  {}", c.detail) })).collect::<Vec<_>>().join("\n")
}
