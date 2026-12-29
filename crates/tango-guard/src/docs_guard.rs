//! Docs guard for tango itself, run as a tango hook. Goal: every feature ships with its docs.
//!
//!   UserPromptSubmit: remember where the turn started (HEAD + a hash of each dirty file).
//!   Stop: if this turn changed code (crates/tango-core/src/, tui/src/, scripts/):
//!     1. the docs coverage must pass (every tool, flag, config key, serve command, … named
//!        in the docs) — otherwise exit 2 with the gaps, every time;
//!     2. if no doc file changed this turn, exit 2 once with a reminder. When the model is sent
//!        back already (stop_hook_active) it may finish, e.g. after saying why no doc changes.
//!
//! Any internal error exits 0: a broken guard must never wedge a turn.
//! Usage: tango-guard docs-guard          (hook mode: event JSON on stdin)
//!        tango-guard docs-guard --check  (just the coverage check)
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// paths whose change can change behaviour a user sees: the Rust core, the TUI and the repo
/// scripts (and this guard's own code, since it decides what "documented" means)
pub fn is_code(f: &str) -> bool {
    let code = Regex::new(r"^(crates/tango-core/src|tui/src|scripts|crates/tango-guard/src)/").unwrap();
    let tests = Regex::new(r"/tests?/").unwrap();
    code.is_match(f) && !tests.is_match(f)
}

/// paths that count as documentation
pub fn is_doc(f: &str) -> bool {
    f == "README.md" || f == "AGENTS.md" || (Regex::new(r"^docs/.+\.md$").unwrap().is_match(f) && !f.starts_with("docs/notes/"))
}

fn git(root: &Path, args: &[&str]) -> String {
    crate::util::git(root, args)
}

fn hash_of(root: &Path, f: &str) -> String {
    match std::fs::read(root.join(f)) {
        Ok(b) => format!("{:x}", Sha256::digest(&b)),
        Err(_) => "gone".to_string(),
    }
}

/// Dirty paths (tracked changes and untracked files) with a content hash each.
fn dirty(root: &Path) -> Vec<(String, String)> {
    let quoted = Regex::new(r#"^"|"$"#).unwrap();
    git(root, &["status", "--porcelain", "--untracked-files=all"])
        .split('\n')
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let f = l.get(3..).unwrap_or("").rsplit(" -> ").next().unwrap_or("").to_string();
            let f = quoted.replace_all(&f, "").into_owned();
            (f.clone(), hash_of(root, &f))
        })
        .collect()
}

fn base_file(root: &Path) -> PathBuf {
    let dir = git(root, &["rev-parse", "--absolute-git-dir"]).trim().to_string();
    if dir.is_empty() { PathBuf::new() } else { PathBuf::from(dir).join("docs-guard-base.json") }
}

pub fn record_base(root: &Path) {
    let f = base_file(root);
    if !f.as_os_str().is_empty() {
        // the same file the Node version wrote (`docs-guard-base.json`): {head, dirty: {path: hash}}
        let dirty: serde_json::Map<String, Value> = dirty(root).into_iter().map(|(p, h)| (p, json!(h))).collect();
        let _ = std::fs::write(&f, json!({"head": git(root, &["rev-parse", "HEAD"]).trim(), "dirty": dirty}).to_string());
    }
}

/// Files changed since the turn started: new commits plus working-tree edits.
pub fn changed_since_base(root: &Path) -> Result<Vec<String>, String> {
    let now = dirty(root);
    let f = base_file(root);
    let text = match std::fs::read_to_string(&f) {
        Ok(t) => t,
        Err(_) => return Ok(now.into_iter().map(|(p, _)| p).collect()), // no baseline: judge by what is dirty
    };
    let base: Value = serde_json::from_str(&text).map_err(|e| format!("docs-guard-base.json: {e}"))?;
    let mut changed: Vec<String> = Vec::new();
    let head = git(root, &["rev-parse", "HEAD"]).trim().to_string();
    let base_head = base["head"].as_str().unwrap_or("");
    if !base_head.is_empty() && base_head != head {
        changed.extend(git(root, &["diff", "--name-only", base_head, &head]).split('\n').filter(|l| !l.is_empty()).map(String::from));
    }
    let base_dirty: Vec<(String, String)> = base["dirty"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect()).unwrap_or_default();
    for (p, h) in &now {
        if base_dirty.iter().find(|(bp, _)| bp == p).map(|(_, bh)| bh) != Some(h) {
            changed.push(p.clone());
        }
    }
    for (p, _) in &base_dirty {
        if !now.iter().any(|(np, _)| np == p) {
            changed.push(p.clone()); // committed or reverted
        }
    }
    Ok(changed)
}

/// The docs coverage gaps, as `docs-check --json` reports them; a crash shows up as one gap.
fn coverage_gaps(root: &Path) -> Vec<(String, String, String)> {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => return vec![("docs-check".into(), "(it crashed)".into(), e.to_string())],
    };
    let args = ["docs-check", "--json"];
    let env = [("DOCS_CHECK_ROOT", root.to_string_lossy().into_owned())];
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (out, err, _) = crate::util::run_timeout(root, &exe.to_string_lossy(), &args, &env, std::time::Duration::from_secs(120));
    let first_error = || err.split('\n').next().unwrap_or("").to_string();
    let parsed: Result<Value, _> = serde_json::from_str(out.trim());
    match parsed {
        Ok(v) => v["gaps"].as_array().map(|a| a.iter().map(|g| (g["kind"].as_str().unwrap_or("").into(), g["name"].as_str().unwrap_or("").into(), g["where"].as_str().unwrap_or("").into())).collect()).unwrap_or_default(),
        Err(_) => vec![("docs-check".into(), "(unreadable output)".into(), first_error())],
    }
}

/// Decide for a Stop event: a message means "send the model back with it".
pub fn stop_verdict(changed: &[String], gaps: &[(String, String, String)], stop_hook_active: bool) -> Option<String> {
    let code: Vec<&String> = changed.iter().filter(|f| is_code(f)).collect();
    if code.is_empty() {
        return None;
    }
    if !gaps.is_empty() {
        let list = gaps.iter().take(40).map(|g| format!("- {} `{}` → {}", g.0, g.1, g.2)).collect::<Vec<_>>().join("\n");
        return Some(format!("docs coverage: {} item(s) are not documented. Add each to the doc section named:\n{list}\nCheck with: cargo run -q -p tango-guard -- docs-check", gaps.len()));
    }
    if changed.iter().any(|f| is_doc(f)) || stop_hook_active {
        return None;
    }
    Some(format!(
        "This turn changed code but no documentation:\n{}\nIf behaviour, commands, tools, flags, config keys or the serve protocol changed, update docs/reference.md (reference) and docs/handbook.md (user guide; slash commands also need SLASH in tui/src/app/commands.rs and run_slash in tui/src/app/slash.rs). If nothing user-visible changed, say so in one line and finish.",
        code.iter().take(15).map(|f| format!("- {f}")).collect::<Vec<_>>().join("\n")
    ))
}

fn run(root: &Path, args: &[String]) -> Result<i32, String> {
    let root = root.to_path_buf();
    if args.iter().any(|a| a == "--check") {
        let gaps = coverage_gaps(&root);
        for g in &gaps {
            println!("{}: {} → {}", g.0, g.1, g.2);
        }
        return Ok(if gaps.is_empty() { 0 } else { 1 });
    }
    let mut raw = String::new();
    use std::io::Read;
    let _ = std::io::stdin().read_to_string(&mut raw);
    let ev: Value = if raw.trim().is_empty() { json!({}) } else { serde_json::from_str(&raw).map_err(|e| format!("event: {e}"))? };
    let s = |k: &str| ev[k].as_str().unwrap_or("").to_string();
    if s("hook_event_name") == "UserPromptSubmit" {
        record_base(&root);
        return Ok(0);
    }
    if s("hook_event_name") != "Stop" {
        return Ok(0);
    }
    let changed = changed_since_base(&root)?;
    let msg = stop_verdict(&changed, &coverage_gaps(&root), ev["stop_hook_active"] == json!(true));
    match msg {
        None => Ok(0),
        Some(m) => {
            eprintln!("{m}");
            Ok(2)
        }
    }
}

pub fn main(args: &[String]) -> i32 {
    let root: PathBuf = std::env::var_os("TANGO_PROJECT_DIR").map_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")), PathBuf::from);
    // not a tango checkout
    if !root.join("crates/tango-core/src/hooks.rs").exists() {
        return 0;
    }
    match run(&root, args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("docs-guard: {e} (ignored)");
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_and_docs_are_told_apart() {
        assert!(is_code("crates/tango-core/src/serve.rs"));
        assert!(is_code("tui/src/app.rs"));
        assert!(is_code("scripts/package.sh"));
        assert!(is_code("crates/tango-guard/src/docs_check.rs"));
        assert!(!is_code("crates/tango-core/src/tests/x.rs"), "tests are not behaviour");
        assert!(!is_code("Cargo.lock"));
        assert!(is_doc("README.md"));
        assert!(is_doc("AGENTS.md"));
        assert!(is_doc("docs/handbook.md"));
        assert!(!is_doc("docs/notes/x.md"));
        assert!(!is_doc("crates/tango-core/README.md"));
    }

    fn g(kind: &str, name: &str, where_: &str) -> (String, String, String) {
        (kind.into(), name.into(), where_.into())
    }

    #[test]
    fn a_verdict_only_for_a_turn_that_changed_code() {
        assert_eq!(stop_verdict(&["README.md".to_string()], &[], false), None, "docs only");
        assert_eq!(stop_verdict(&["tui/src/tests/a.rs".to_string()], &[], false), None, "tests only");
    }

    #[test]
    fn gaps_send_back_every_time() {
        let code = vec!["tui/src/app.rs".to_string(), "README.md".to_string()];
        let v = stop_verdict(&code, &[g("tool", "lsp", "README.md")], true).unwrap();
        assert!(v.starts_with("docs coverage: 1 item(s) are not documented."));
        assert!(v.contains("- tool `lsp` → README.md"));
    }

    #[test]
    fn a_turn_is_judged_against_where_it_started() {
        let root = std::env::temp_dir().join(format!("tango-guard-base-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("tui/src")).unwrap();
        let git = |args: &[&str]| assert!(crate::util::git_in(&root, args).1, "git {:?}", args);
        git(&["init", "-q"]);
        git(&["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "c0"]);
        std::fs::write(root.join("tui/src/app.rs"), "a").unwrap();
        let _ = std::fs::remove_file(base_file(&root));
        record_base(&root);
        let c = changed_since_base(&root).unwrap();
        assert!(c.is_empty(), "nothing changed since the prompt: {c:?} status {:?}", crate::util::git(&root, &["status", "--porcelain", "--untracked-files=all"]));

        std::fs::write(root.join("tui/src/app.rs"), "b").unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/handbook.md"), "x").unwrap();
        let mut changed = changed_since_base(&root).unwrap();
        changed.sort();
        assert_eq!(changed, vec!["docs/handbook.md", "tui/src/app.rs"], "an edit and a new file");

        std::fs::remove_file(root.join("tui/src/app.rs")).unwrap();
        assert!(changed_since_base(&root).unwrap().contains(&"tui/src/app.rs".to_string()), "a reverted file counts");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn no_doc_change_reminds_once() {
        let code = vec!["tui/src/app.rs".to_string()];
        assert!(stop_verdict(&code, &[], false).unwrap().starts_with("This turn changed code but no documentation"));
        assert_eq!(stop_verdict(&[code[0].clone(), "docs/handbook.md".to_string()], &[], false), None, "a doc changed");
        assert_eq!(stop_verdict(&code, &[], true), None, "already sent back once");
    }
}
