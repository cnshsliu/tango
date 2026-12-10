//! Repo-local guard for tango's own hook code (Rust: crates/tango-core/src/hooks.rs and the
//! host bus that fires events), itself run as a tango hook.
//!
//!   PostToolUse (edit|write) on hook code: every HOOK_EVENTS entry must be named by a
//!     `#[test]` in crates/tango-core/src; one without → exit 2.
//!   Stop: hook code changed (uncommitted, or committed but not pushed) → the coverage check
//!     plus the hook tests must pass; any failure → exit 2 so the model goes back and fixes it.
//!     Verified once per content of the hook files (a stamp under .git).
//!
//! Coverage: a `#[test]` in crates/tango-core/src whose body names the event covers it. The
//! per-event tests live in crates/tango-core/src/host_hook_tests.rs (one per event, through the
//! real bus with a hook that really runs).
//!
//! Outside the tango repo (no crates/tango-core/src/hooks.rs in the cwd) it does nothing.
//! Usage: tango-guard hook-guard [--check]   (--check: run everything, no stdin)
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// files whose change means "hook code changed"
pub const HOOK_PATHS: [&str; 3] = ["crates/tango-core/src/hooks.rs", "crates/tango-core/src/host.rs", "scripts/hooks"];
const CORE: &str = "crates/tango-core/src";

/// The events HOOK_EVENTS declares.
pub fn hook_events(hooks_src: &str) -> Vec<String> {
    let m = Regex::new(r"HOOK_EVENTS: &\[&str\] = &\[([^\]]*)\]").unwrap().captures(hooks_src);
    match m {
        None => vec!["(HOOK_EVENTS not found in crates/tango-core/src/hooks.rs)".to_string()],
        Some(c) => Regex::new(r#""([A-Za-z]+)""#).unwrap().captures_iter(&c[1]).map(|x| x[1].to_string()).collect(),
    }
}

/// `[name, body]` of every `#[test] fn` in a Rust file (brace matched).
pub fn test_bodies(src: &str) -> Vec<(String, String)> {
    let re = Regex::new(r"#\[test\]\s*(?:#\[[^\]]*\]\s*)*fn ([A-Za-z0-9_]+)\s*\(").unwrap();
    let mut out = Vec::new();
    for m in re.captures_iter(src) {
        let whole = m.get(0).unwrap().end();
        let Some(i) = src[whole..].find('{').map(|i| whole + i) else { break };
        let bytes = src.as_bytes();
        let mut depth = 0usize;
        let mut j = i;
        while j < bytes.len() {
            match bytes[j] {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        out.push((m[1].to_string(), src[i..=(j.min(src.len() - 1))].to_string()));
    }
    out
}

/// Events HOOK_EVENTS declares that no `#[test]` of the core names.
pub fn uncovered_events(hooks_src: &str, core_dir: &Path) -> Vec<String> {
    let mut tests = Vec::new();
    for f in crate::util::walk(core_dir).into_iter().filter(|f| f.ends_with(".rs")) {
        tests.extend(test_bodies(&crate::util::read(&core_dir.join(&f))));
    }
    hook_events(hooks_src).into_iter().filter(|ev| !tests.iter().any(|(_, body)| body.contains(&format!("\"{ev}\"")) || body.contains(&format!("'{ev}'")))).collect()
}

/// The message for events without a test: None when every event is covered.
pub fn coverage_problem(missing: &[String]) -> Option<String> {
    if missing.is_empty() {
        return None;
    }
    Some(format!(
        "hook events without a Rust test ({}): {}.\nAdd a #[test] in crates/tango-core/src that names the event (crates/tango-core/src/host_hook_tests.rs has one per event: the hook is fired through the bus and its payload and verdict are checked), update docs/reference.md \"Hooks\", then run: cargo run -q -p tango-guard -- hook-guard --check",
        missing.len(),
        missing.join(", ")
    ))
}

fn coverage(root: &Path) -> Option<String> {
    coverage_problem(&uncovered_events(&crate::util::read(&root.join(HOOK_PATHS[0])), &root.join(CORE)))
}

fn run_hook_tests(root: &Path) -> Option<String> {
    let (out, err, code) = crate::util::run_timeout(root, "cargo", &["test", "-q", "-p", "tango-core", "hooks"], &[], std::time::Duration::from_secs(110));
    if code == Some(0) {
        return None;
    }
    if code.is_none() && err.is_empty() && out.is_empty() {
        return Some("hook tests did not finish in 110s (run `cargo test -p tango-core hooks` yourself)".to_string());
    }
    let problem = Regex::new(r"FAILED|^error|panicked at|assertion").unwrap();
    let both = format!("{out}\n{err}");
    let fails = both.split('\n').filter(|l| problem.is_match(l)).take(30).collect::<Vec<_>>().join("\n");
    Some(format!("hook tests failed (cargo test -p tango-core hooks):\n{}", if fails.is_empty() { both.chars().rev().take(2000).collect::<String>().chars().rev().collect::<String>() } else { fails }))
}

/// Hook files changed in the working tree, or in commits not yet on the upstream.
fn changed_hook_files(root: &Path) -> Vec<String> {
    let paths: Vec<&str> = HOOK_PATHS.to_vec();
    let list = |out: String| out.split('\n').filter(|l| !l.is_empty()).map(|l| l.get(3..).unwrap_or(l).to_string()).collect::<Vec<_>>();
    let mut args = vec!["status", "--porcelain", "--"];
    args.extend(&paths);
    let mut all = list(crate::util::git(root, &args));
    let mut diff = vec!["diff", "--name-only", "@{u}", "HEAD", "--"];
    diff.extend(&paths);
    let (ahead, ok) = crate::util::git_in(root, &diff);
    if ok {
        for a in list(ahead) {
            if !all.contains(&a) {
                all.push(a);
            }
        }
    }
    all
}

/// Content hash of every hook file: the cache key for "already verified".
fn hook_hash(root: &Path) -> String {
    fn walk(h: &mut Sha256, root: &Path, p: &str) {
        let abs = root.join(p);
        match std::fs::metadata(&abs) {
            Ok(m) if m.is_dir() => {
                let mut files: Vec<String> = std::fs::read_dir(&abs).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
                files.sort();
                for f in files {
                    walk(h, root, &format!("{p}/{f}"));
                }
            }
            Ok(_) => {
                h.update(format!("{p}\0"));
                h.update(crate::util::read(&abs));
            }
            Err(_) => {}
        }
    }
    let mut h = Sha256::new();
    for p in HOOK_PATHS {
        walk(&mut h, root, p);
    }
    format!("{:x}", h.finalize())
}

/// Where git keeps this checkout's metadata: `.git` in a plain clone, the `.git/worktrees/<name>`
/// directory `git worktree` made (its `.git` is a file, so nothing can be written under it), or
/// None outside a repository.
pub fn git_dir(cwd: &Path) -> Option<PathBuf> {
    let (out, ok) = crate::util::git_in(cwd, &["rev-parse", "--git-dir"]);
    if !ok {
        return None;
    }
    let dir = cwd.join(out.trim());
    std::fs::metadata(&dir).ok().filter(|m| m.is_dir()).map(|_| dir)
}

fn stamp_path(root: &Path) -> Option<PathBuf> {
    git_dir(root).map(|d| d.join("hook-guard-ok"))
}

fn verified(root: &Path) -> bool {
    stamp_path(root).is_some_and(|p| crate::util::read(&p) == hook_hash(root))
}

fn mark_verified(root: &Path) {
    if let Some(p) = stamp_path(root) {
        let _ = std::fs::write(p, hook_hash(root));
    }
}

/// Is `p` one of the hook files, or a file under a hook directory?
fn is_hook_path(p: &str) -> bool {
    HOOK_PATHS.iter().any(|h| p == *h || p.starts_with(&format!("{h}/")))
}

/// Resolve symlinks (macOS /var → /private/var) so paths compare; a new file → its dir's real path.
fn real(p: &Path) -> PathBuf {
    if let Ok(r) = std::fs::canonicalize(p) {
        return r;
    }
    let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()).join(p.file_name().unwrap_or_default())
}

fn run(root: &Path, args: &[String], stdin: &str) -> Result<Option<String>, String> {
    if args.iter().any(|a| a == "--check") {
        return Ok(coverage(root).or_else(|| run_hook_tests(root)));
    }
    let ev: Value = if stdin.trim().is_empty() { json!({}) } else { serde_json::from_str(stdin).map_err(|e| format!("event: {e}"))? };
    let name = ev["hook_event_name"].as_str().unwrap_or("");
    if name == "PostToolUse" {
        let Some(p) = ev["tool_input"]["path"].as_str() else { return Ok(None) };
        let base = ev["cwd"].as_str().map(Path::new).unwrap_or(root);
        let abs = real(&base.join(p));
        let Ok(rel) = abs.strip_prefix(root) else { return Ok(None) };
        let rel = rel.to_string_lossy().replace('\\', "/");
        if !is_hook_path(&rel) {
            return Ok(None);
        }
        return Ok(coverage(root));
    }
    if name == "Stop" {
        if changed_hook_files(root).is_empty() || verified(root) {
            return Ok(None);
        }
        // keeps blocking while it fails; tango stops honoring a Stop hook after 3 sends
        return match coverage(root).or_else(|| run_hook_tests(root)) {
            None => {
                mark_verified(root);
                Ok(None)
            }
            Some(problem) => Ok(Some(problem)),
        };
    }
    Ok(None)
}

/// A blocking reason: exit 2 with it on stderr.
fn block(reason: String) -> i32 {
    eprintln!("{reason}");
    2
}

pub fn main(args: &[String]) -> i32 {
    let root = real(&std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    if !root.join(HOOK_PATHS[0]).exists() {
        return 0; // not the tango repo
    }
    let mut stdin = String::new();
    use std::io::Read;
    let _ = std::io::stdin().read_to_string(&mut stdin);
    let check = args.iter().any(|a| a == "--check");
    match run(&root, args, &stdin) {
        Ok(None) => {
            if check {
                mark_verified(&root);
                println!("hook coverage ok, hook tests pass");
            }
            0
        }
        Ok(Some(problem)) => block(problem),
        Err(e) => {
            eprintln!("hook-guard: {e}");
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOOKS: &str = "pub const HOOK_EVENTS: &[&str] = &[\"PreToolUse\", \"Stop\", \"Notify\"];\n";

    #[test]
    fn the_events_come_off_hook_events() {
        assert_eq!(hook_events(HOOKS), vec!["PreToolUse", "Stop", "Notify"]);
        assert_eq!(hook_events("nothing"), vec!["(HOOK_EVENTS not found in crates/tango-core/src/hooks.rs)"]);
    }

    #[test]
    fn a_test_body_is_brace_matched() {
        let src = "#[test]\nfn a() {\n    let s = \"}\";\n    if x { y(); }\n}\n#[test]\n#[should_panic]\nfn b(s: u8) -> () { z(); }\nfn c() {}\n";
        let t = test_bodies(src);
        assert_eq!(t.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);
        assert!(t[0].1.starts_with('{') && t[0].1.ends_with('}'));
    }

    #[test]
    fn an_event_is_covered_by_a_test_that_names_it() {
        let dir = std::env::temp_dir().join(format!("tango-guard-cov-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "#[test]\nfn t() { run(\"PreToolUse\"); }\n").unwrap();
        std::fs::write(dir.join("b.rs"), "#[test]\nfn u() { run('Stop'); }\n").unwrap();
        assert_eq!(uncovered_events(HOOKS, &dir), vec!["Notify"]);
        let msg = coverage_problem(&["Notify".to_string()]).unwrap();
        assert!(msg.starts_with("hook events without a Rust test (1): Notify."));
        assert_eq!(coverage_problem(&[]), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hook_paths_and_their_files_count() {
        assert!(is_hook_path("crates/tango-core/src/hooks.rs"));
        assert!(is_hook_path("scripts/hooks/x.sh"));
        assert!(!is_hook_path("crates/tango-core/src/hooks2.rs"));
        assert!(!is_hook_path("tui/src/app.rs"));
    }
}
