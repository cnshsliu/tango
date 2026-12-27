//! OS-enforced worker command sandboxing.
//!
//! macOS uses `sandbox-exec` profiles; Linux uses bubblewrap (`bwrap`) when
//! user namespaces allow it. Unsupported/unavailable platforms report an
//! explicit degraded status and refuse high-risk task execution in the worker
//! driver rather than silently running unconfined.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct SandboxStatus {
    pub available: bool,
    pub backend: String,
    pub enforced: Vec<String>,
    pub degraded_reasons: Vec<String>,
}

impl SandboxStatus {
    pub fn to_json(&self) -> Value {
        json!({
            "available": self.available,
            "backend": self.backend,
            "enforced": self.enforced,
            "degradedReasons": self.degraded_reasons,
        })
    }
}

static AVAILABLE: OnceLock<bool> = OnceLock::new();

fn probe_available() -> bool {
    *AVAILABLE.get_or_init(|| {
        #[cfg(target_os = "macos")]
        {
            let binary = Path::new("/usr/bin/sandbox-exec");
            if !binary.is_file() {
                return false;
            }
            return Command::new(binary)
                .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
                .status()
                .map(|status| status.success())
                .unwrap_or(false);
        }
        #[cfg(target_os = "linux")]
        {
            let Some(binary) = which("bwrap") else {
                return false;
            };
            return Command::new(binary)
                .args(["--ro-bind", "/", "/", "/bin/true"])
                .status()
                .map(|status| status.success())
                .unwrap_or(false);
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            crate::sandbox_win::probe()
        }
    })
}

#[cfg(target_os = "linux")]
fn which(program: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn status() -> SandboxStatus {
    let available = probe_available();
    #[cfg(target_os = "macos")]
    let backend = "sandbox-exec".to_string();
    #[cfg(target_os = "linux")]
    let backend = "bwrap".to_string();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let backend = "appcontainer".to_string();
    let mut enforced = Vec::new();
    let mut degraded = Vec::new();
    if available {
        match backend.as_str() {
            "sandbox-exec" => {
                enforced.push("filesystem write confined to worktree/git-common/temp".to_string());
                enforced.push("network denied".to_string());
            }
            "bwrap" => {
                enforced.push("filesystem write confined to worktree/git-common/temp".to_string());
                enforced.push("network namespace unshared (network denied)".to_string());
            }
            "appcontainer" => {
                enforced.push(
                    "AppContainer filesystem access confined to worktree/git-common/temp"
                        .to_string(),
                );
                enforced.push("AppContainer network capabilities denied".to_string());
            }
            _ => {}
        }
    } else {
        degraded.push(
            "OS-enforced sandbox is unavailable on this platform/environment; high-risk tasks are refused"
                .to_string(),
        );
    }
    SandboxStatus {
        available,
        backend,
        enforced,
        degraded_reasons: degraded,
    }
}

/// Returns the refusal reason when a task requires OS-enforced confinement that
/// is unavailable on this platform. Low/medium tasks may run in documented
/// degraded mode; high-risk tasks are refused rather than run unconfined.
pub fn confinement_refusal(status: &SandboxStatus, risk: &str) -> Option<String> {
    if !status.available && status.degraded_reasons.iter().all(|r| r.is_empty()) == false {
        // degrade reasons present: keep reporting them in evidence/status.
    }
    if !status.available && risk == "high" {
        Some(format!(
            "high-risk task refused: OS-enforced sandbox is unavailable ({})",
            status.degraded_reasons.join("; ")
        ))
    } else {
        None
    }
}

pub fn status_json() -> Value {
    status().to_json()
}

fn git_common_dir(cwd: &Path) -> Option<PathBuf> {
    git_rev_parse_path(cwd, "--git-common-dir")
}

fn git_rev_parse_path(cwd: &Path, flag: &str) -> Option<PathBuf> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--path-format=absolute", flag])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        return None;
    }
    let path = PathBuf::from(text);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(cwd.join(path))
    }
}

#[cfg(target_os = "macos")]
fn quote_profile_path(path: &Path) -> String {
    let text = path.display().to_string();
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn canonical_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn path_variants(path: &Path) -> Vec<PathBuf> {
    let mut variants = vec![path.to_path_buf()];
    let canonical = canonical_or_self(path);
    if canonical != path {
        variants.push(canonical);
    }
    variants
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn push_unique(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.iter().any(|existing| existing == &path) {
        paths.push(path);
    }
}

/// Host Tango homes that may contain long-lived credentials (`env`, model
/// catalogs, keys, gateway configuration). Native workers receive an isolated
/// temporary `TANGO_HOME`, so the real user home and any inherited
/// `TANGO_HOME` remain host-only and must be hidden from the sandbox.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn host_tango_homes() -> Vec<PathBuf> {
    let mut homes = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            push_unique(&mut homes, PathBuf::from(home).join(".tango"));
        }
    }
    if let Ok(tango_home) = std::env::var("TANGO_HOME") {
        if !tango_home.is_empty() {
            push_unique(&mut homes, PathBuf::from(tango_home));
        }
    }
    let mut expanded = Vec::new();
    for home in homes {
        for variant in path_variants(&home) {
            push_unique(&mut expanded, variant);
        }
    }
    expanded
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn is_host_tango_home(path: &Path) -> bool {
    let canonical = canonical_or_self(path);
    let homes = host_tango_homes();
    homes.iter().any(|home| {
        let canonical_home = canonical_or_self(home);
        home == path || home == &canonical || canonical_home == path || canonical_home == canonical
    })
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn has_runtime_markers(root: &Path) -> bool {
    ["auth.token", "runtime.json", "runtime.lock", "db"]
        .iter()
        .any(|name| root.join(name).exists())
}

/// Locates the Runtime worktrees directory for a worker cwd. A plain
/// `~/.tango/worktrees` tree holds interactive session worktrees, not Swarm
/// runtime worktrees; it is only treated as a runtime worktrees root when its
/// parent actually carries runtime metadata (`auth.token`, DB, etc.).
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn worktrees_root(cwd: &Path) -> Option<PathBuf> {
    let cwd = canonical_or_self(cwd);
    for ancestor in cwd.ancestors() {
        if ancestor.file_name().and_then(|n| n.to_str()) == Some("worktrees") {
            let root = ancestor.to_path_buf();
            if let Some(parent) = root.parent() {
                if is_host_tango_home(parent) && !has_runtime_markers(parent) {
                    continue;
                }
            }
            return Some(root);
        }
    }
    None
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn is_session_worktrees_root(root: &Path) -> bool {
    root.parent()
        .map(|parent| is_host_tango_home(parent) && !has_runtime_markers(parent))
        .unwrap_or(false)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn runtime_root(cwd: &Path) -> Option<PathBuf> {
    let worktrees = worktrees_root(cwd)?;
    if is_session_worktrees_root(&worktrees) {
        return None;
    }
    worktrees.parent().map(Path::to_path_buf)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn default_user_tango_home() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".tango"))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn host_tango_home_sensitive_roots(home: &Path) -> Vec<PathBuf> {
    let default_home = default_user_tango_home();
    let skip_worktrees = default_home
        .as_ref()
        .map(|default| {
            let canonical_default = canonical_or_self(default);
            let canonical_home = canonical_or_self(home);
            default == home || canonical_default == canonical_home
        })
        .unwrap_or(false);
    let mut out = Vec::new();
    match std::fs::metadata(home) {
        Ok(metadata) if metadata.is_dir() => {
            match std::fs::read_dir(home) {
                Ok(entries) => {
                    for entry in entries.flatten() {
                        if skip_worktrees && entry.file_name() == "worktrees" {
                            // ~/.tango/worktrees holds interactive project and
                            // test-repo checkouts; keep those reachable while
                            // hiding env/config/keys/swarm state beside them.
                            continue;
                        }
                        for variant in path_variants(&entry.path()) {
                            push_unique(&mut out, variant);
                        }
                    }
                }
                Err(_) => {
                    for variant in path_variants(home) {
                        push_unique(&mut out, variant);
                    }
                }
            }
        }
        Ok(_) => {
            for variant in path_variants(home) {
                push_unique(&mut out, variant);
            }
        }
        Err(_) => {}
    }
    out
}

/// Sensitive host roots hidden from read access inside native worker sandboxes:
/// the Runtime root (auth token, SQLite DB, objects, logs, other worktrees),
/// the real user's `~/.tango` (env/config/keys), and any inherited host
/// `TANGO_HOME`. Protected worktree/git/project/program paths are excluded
/// from the recursive denial/mask walk so they remain reachable.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn sensitive_roots(cwd: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for home in host_tango_homes() {
        for root in host_tango_home_sensitive_roots(&home) {
            push_unique(&mut roots, root);
        }
    }
    if let Some(root) = runtime_root(cwd) {
        for variant in path_variants(&root) {
            push_unique(&mut roots, variant);
        }
    }
    if let Ok(swarm_home) = std::env::var("TANGO_SWARM_HOME") {
        if !swarm_home.is_empty() {
            for variant in path_variants(Path::new(&swarm_home)) {
                push_unique(&mut roots, variant);
            }
        }
    }
    roots
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn project_root_from_git(cwd: &Path) -> Option<PathBuf> {
    let common = git_common_dir(cwd)?;
    if common.file_name().and_then(|n| n.to_str()) == Some(".git") {
        common.parent().map(Path::to_path_buf)
    } else {
        None
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn program_path_variants(program: &str, cwd: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let program_path = Path::new(program);
    if program_path.is_absolute() {
        candidates.push(program_path.to_path_buf());
    } else if program.contains('/') {
        candidates.push(cwd.join(program_path));
    } else if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(program);
            if candidate.is_file() {
                candidates.push(candidate);
                break;
            }
        }
    }
    let mut variants = Vec::new();
    for candidate in candidates {
        for variant in path_variants(&candidate) {
            push_unique(&mut variants, variant);
        }
    }
    variants
}

/// Readable subtrees that must stay accessible even when they live under a
/// hidden runtime/Tango root: the worktree itself, Git metadata, the project
/// repository (for checkouts under `~/.tango/worktrees`), and the agent
/// program path.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn protected_read_paths(cwd: &Path, program: &str) -> Vec<PathBuf> {
    let mut protected = Vec::new();
    for variant in path_variants(cwd) {
        push_unique(&mut protected, variant);
    }
    if let Some(common) = git_common_dir(cwd) {
        for variant in path_variants(&common) {
            push_unique(&mut protected, variant);
        }
    }
    if let Some(git_dir) = git_rev_parse_path(cwd, "--git-dir") {
        for variant in path_variants(&git_dir) {
            push_unique(&mut protected, variant);
        }
    }
    if let Some(project) = project_root_from_git(cwd) {
        for variant in path_variants(&project) {
            push_unique(&mut protected, variant);
        }
    }
    for variant in program_path_variants(program, cwd) {
        push_unique(&mut protected, variant);
    }
    protected
}

/// Computes hidden roots and protected paths for a sandboxed worker. Sibling
/// worktree directories are derived by `collect_hidden_tree` from the
/// Runtime/Tango roots with the current worktree, Git metadata, project and
/// program protected.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn protection_lists(cwd: &Path, program: &str) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let sensitive = sensitive_roots(cwd);
    let mut protected = protected_read_paths(cwd, program);
    // Protect the program's parent directory from recursive masking when it
    // sits deep enough below a hidden root, so a large toolchain directory
    // does not turn into hundreds of hidden entries.
    for program_path in program_path_variants(program, cwd) {
        let Some(parent) = program_path.parent() else {
            continue;
        };
        let parent_canonical = canonical_or_self(parent);
        let under_sensitive: Vec<&PathBuf> = sensitive
            .iter()
            .filter(|root| {
                let root_canonical = canonical_or_self(root);
                parent.starts_with(root)
                    || parent.starts_with(&root_canonical)
                    || parent_canonical.starts_with(root)
                    || parent_canonical.starts_with(&root_canonical)
            })
            .collect();
        let deep_enough = !under_sensitive.is_empty()
            && under_sensitive.iter().all(|root| {
                let root_canonical = canonical_or_self(root);
                let depth_parent = parent.components().count();
                let depth_root = root
                    .components()
                    .count()
                    .min(root_canonical.components().count());
                depth_parent >= depth_root + 3
            });
        let is_sensitive_root = sensitive.iter().any(|root| {
            root == parent
                || root == &parent_canonical
                || canonical_or_self(root) == parent_canonical
        });
        if deep_enough && !is_sensitive_root {
            for variant in path_variants(parent) {
                push_unique(&mut protected, variant);
            }
        }
    }
    let mut roots = sensitive;
    if let Some(worktrees) = worktrees_root(cwd) {
        for variant in path_variants(&worktrees) {
            push_unique(&mut roots, variant);
        }
    }
    (roots, protected)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HiddenKind {
    Dir,
    File,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Clone, Debug)]
struct HiddenEntry {
    path: PathBuf,
    kind: HiddenKind,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn collect_hidden_entries(path: &Path, protected: &[PathBuf], out: &mut Vec<HiddenEntry>) {
    let canonical = canonical_or_self(path);
    if protected.iter().any(|p| p == path || p == &canonical) {
        return;
    }
    let contains_protected = protected
        .iter()
        .any(|p| p.starts_with(path) || p.starts_with(&canonical));
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(_) => return,
    };
    if metadata.file_type().is_symlink() {
        if let Ok(target) = std::fs::canonicalize(path) {
            if target != path {
                collect_hidden_entries(&target, protected, out);
            }
        }
        return;
    }
    if contains_protected {
        if metadata.is_dir() {
            if let Ok(entries) = std::fs::read_dir(path) {
                let mut children: Vec<PathBuf> =
                    entries.flatten().map(|entry| entry.path()).collect();
                children.sort();
                for child in children {
                    collect_hidden_entries(&child, protected, out);
                }
            }
        }
        return;
    }
    out.push(HiddenEntry {
        path: path.to_path_buf(),
        kind: if metadata.is_dir() {
            HiddenKind::Dir
        } else {
            HiddenKind::File
        },
    });
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn collect_hidden_tree(roots: &[PathBuf], protected: &[PathBuf]) -> Vec<HiddenEntry> {
    let mut entries = Vec::new();
    for root in roots {
        collect_hidden_entries(root, protected, &mut entries);
    }
    let mut deduped: Vec<HiddenEntry> = Vec::new();
    for entry in entries {
        if !deduped.iter().any(|existing| existing.path == entry.path) {
            deduped.push(entry);
        }
    }
    deduped.sort_by_key(|entry| entry.path.components().count());
    let mut final_entries: Vec<HiddenEntry> = Vec::new();
    for entry in deduped {
        let covered = final_entries.iter().any(|kept| {
            kept.kind == HiddenKind::Dir
                && entry.path.starts_with(&kept.path)
                && entry.path != kept.path
        });
        if !covered {
            final_entries.push(entry);
        }
    }
    final_entries
}

#[cfg(target_os = "macos")]
fn macos_profile(cwd: &Path, program: &str) -> String {
    let mut allow = vec![
        quote_profile_path(&canonical_or_self(cwd)),
        "\"/private/tmp\"".to_string(),
        "\"/tmp\"".to_string(),
    ];
    let temp = canonical_or_self(&std::env::temp_dir());
    if let Some(temp) = temp.to_str() {
        allow.push(quote_profile_path(Path::new(temp)));
    }
    if let Some(git_dir) = git_common_dir(cwd) {
        allow.push(quote_profile_path(&canonical_or_self(&git_dir)));
    }
    allow.sort();
    allow.dedup();
    let mut profile = format!(
        "(version 1)(allow default)(deny network*)(deny file-write*)(allow file-write* (literal \"/dev/null\") (subpath {}))",
        allow.join(") (subpath ")
    );

    let (roots, protected) = protection_lists(cwd, program);
    for entry in collect_hidden_tree(&roots, &protected) {
        profile.push_str(&format!(
            "(deny file-read* (subpath {}))",
            quote_profile_path(&entry.path)
        ));
    }
    profile
}

/// Runs an executable directly inside the OS sandbox (no shell parsing), preserving argument
/// boundaries exactly — used by the native agent worker so task prompts can contain newlines.
pub fn program_command(program: &str, args: &[String], cwd: &Path) -> (Command, bool) {
    let available = probe_available();
    #[cfg(target_os = "macos")]
    if available {
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.arg("-p")
            .arg(macos_profile(cwd, program))
            .arg(program)
            .args(args);
        return (cmd, true);
    }
    #[cfg(target_os = "linux")]
    if available {
        if let Some(bwrap) = which("bwrap") {
            let mut cmd = Command::new(bwrap);
            cmd.args([
                "--die-with-parent",
                "--unshare-net",
                "--ro-bind",
                "/",
                "/",
                "--dev-bind",
                "/dev",
                "/dev",
                "--proc",
                "/proc",
            ]);
            let cwd_text = cwd.display().to_string();
            cmd.args(["--bind", &cwd_text, &cwd_text]);
            if let Some(git_dir) = git_common_dir(cwd) {
                let git_text = git_dir.display().to_string();
                cmd.args(["--bind", &git_text, &git_text]);
            }
            let temp = std::env::temp_dir();
            let temp_text = temp.display().to_string();
            cmd.args(["--bind", &temp_text, &temp_text]);
            if cwd_text != temp_text && !cwd_text.starts_with(&temp_text) {
                cmd.args(["--bind", "/tmp", "/tmp"]);
            }

            let (roots, protected) = protection_lists(cwd, program);
            for entry in collect_hidden_tree(&roots, &protected) {
                let text = entry.path.display().to_string();
                match entry.kind {
                    HiddenKind::Dir => {
                        cmd.args(["--tmpfs", &text]);
                    }
                    HiddenKind::File => {
                        cmd.args(["--ro-bind", "/dev/null", &text]);
                    }
                }
            }
            cmd.args(["--chdir", &cwd_text, program]).args(args);
            return (cmd, true);
        }
    }
    #[cfg(windows)]
    if available {
        if let Ok(exe) = std::env::current_exe() {
            use sha2::{Digest, Sha256};
            let normalized = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
            let digest = format!("{:x}", Sha256::digest(normalized.to_string_lossy().as_bytes()));
            let tag = &digest[..16];
            let unique = format!("{tag}.{}", std::process::id());
            let scratch = std::env::temp_dir().join(format!("tango-swarm-tmp-{unique}"));
            let _ = std::fs::create_dir_all(&scratch);
            let mut cmd = Command::new(exe);
            cmd.arg("__sandbox_exec")
                .arg("--profile")
                .arg(format!("tango.swarm.{unique}"))
                .arg("--cwd")
                .arg(cwd)
                .arg("--writable")
                .arg(cwd)
                .arg("--writable")
                .arg(&scratch);
            if let Some(git_dir) = git_common_dir(cwd) {
                cmd.arg("--writable").arg(git_dir);
            }
            cmd.env("TEMP", &scratch).env("TMP", &scratch);
            cmd.arg("--").arg(program).args(args);
            return (cmd, true);
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    let _ = available;
    let mut cmd = Command::new(program);
    cmd.args(args);
    (cmd, false)
}

/// Builds the shell command used to execute a worker task command, applying
/// an OS sandbox when available. Returns the command and whether confinement
/// was actually applied.
pub fn shell_command(command: &str, cwd: &Path) -> (Command, bool) {
    #[cfg(windows)]
    {
        if probe_available() {
            let comspec = {
                let mut value = None;
                for key in ["ComSpec", "COMSPEC"] {
                    if let Ok(v) = std::env::var(key) {
                        if !v.is_empty() {
                            value = Some(v);
                            break;
                        }
                    }
                }
                value.unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".into())
            };
            let args = vec!["/C".to_string(), command.to_string()];
            let (cmd, confined) = program_command(&comspec, &args, cwd);
            if confined {
                return (cmd, true);
            }
        }
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", command]);
        let _ = cwd;
        return (cmd, false);
    }
    #[cfg(not(windows))]
    {
        program_command("/bin/sh", &["-c".to_string(), command.to_string()], cwd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(available: bool) -> SandboxStatus {
        SandboxStatus {
            available,
            backend: "none".into(),
            enforced: vec![],
            degraded_reasons: if available {
                vec![]
            } else {
                vec!["sandbox backend unavailable".into()]
            },
        }
    }

    #[test]
    fn confinement_refusal_blocks_high_risk_only_when_unavailable() {
        assert!(confinement_refusal(&status(true), "high").is_none());
        assert!(confinement_refusal(&status(false), "low").is_none());
        assert!(confinement_refusal(&status(false), "medium").is_none());
        let refusal = confinement_refusal(&status(false), "high").unwrap();
        assert!(refusal.contains("high-risk task refused"), "{refusal}");
        assert!(refusal.contains("sandbox backend unavailable"), "{refusal}");
    }
}
