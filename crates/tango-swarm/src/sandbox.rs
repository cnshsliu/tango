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
/// Locates the Runtime root for a per-task workspace laid out as
/// `<runtime>/workspaces/<task>`. The `workspaces` directory itself and every
/// sibling task are intentionally hidden while the exact task workspace stays
/// reachable/writable.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn workspace_runtime_root(task_workspace: &Path) -> Option<PathBuf> {
    for candidate in path_variants(task_workspace) {
        for ancestor in candidate.ancestors() {
            if ancestor.file_name().and_then(|n| n.to_str()) == Some("workspaces") {
                return ancestor.parent().map(Path::to_path_buf);
            }
        }
    }
    None
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn sensitive_roots_for_workspace(cwd: &Path, task_workspace: Option<&Path>) -> Vec<PathBuf> {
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
    if let Some(root) = task_workspace.and_then(workspace_runtime_root) {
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
fn protected_read_paths_for_workspace(
    cwd: &Path,
    program: &str,
    task_workspace: Option<&Path>,
) -> Vec<PathBuf> {
    let mut protected = Vec::new();
    for variant in path_variants(cwd) {
        push_unique(&mut protected, variant);
    }
    if let Some(task_workspace) = task_workspace {
        for variant in path_variants(task_workspace) {
            push_unique(&mut protected, variant);
        }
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
/// worktree/workspace directories are derived by `collect_hidden_tree` from the
/// Runtime/Tango roots with the current worktree, Git metadata, project and
/// program protected.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn protection_lists_for_workspace(
    cwd: &Path,
    program: &str,
    task_workspace: Option<&Path>,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let sensitive = sensitive_roots_for_workspace(cwd, task_workspace);
    let mut protected = protected_read_paths_for_workspace(cwd, program, task_workspace);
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
fn macos_profile_for_workspace(cwd: &Path, program: &str, task_workspace: Option<&Path>) -> String {
    let mut allow = Vec::new();
    match task_workspace {
        Some(task_workspace) => {
            // Per-task no-Git workspace: allow writes to the exact workspace
            // subtree only (never the Runtime root or sibling workspaces).
            for variant in path_variants(task_workspace) {
                allow.push(quote_profile_path(&variant));
            }
        }
        None => {
            allow.push(quote_profile_path(&canonical_or_self(cwd)));
        }
    }
    allow.push("\"/private/tmp\"".to_string());
    allow.push("\"/tmp\"".to_string());
    let temp = canonical_or_self(&std::env::temp_dir());
    if let Some(temp) = temp.to_str() {
        allow.push(quote_profile_path(Path::new(temp)));
    }
    if task_workspace.is_none() {
        if let Some(git_dir) = git_common_dir(cwd) {
            allow.push(quote_profile_path(&canonical_or_self(&git_dir)));
        }
    }
    allow.sort();
    allow.dedup();
    let mut profile = format!(
        "(version 1)(allow default)(deny network*)(deny file-write*)(allow file-write* (literal \"/dev/null\") (subpath {}))",
        allow.join(") (subpath ")
    );

    let (roots, protected) = protection_lists_for_workspace(cwd, program, task_workspace);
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
    program_command_with_optional_workspace(program, args, cwd, None)
}

/// Like [`program_command`], but confines writable filesystem access to an
/// exact per-task workspace root (in addition to the sandbox temp directory).
/// Network access stays denied on every platform.
pub fn program_command_with_workspace(
    program: &str,
    args: &[String],
    cwd: &Path,
    task_workspace_root: &Path,
) -> (Command, bool) {
    program_command_with_optional_workspace(program, args, cwd, Some(task_workspace_root))
}

fn program_command_with_optional_workspace(
    program: &str,
    args: &[String],
    cwd: &Path,
    task_workspace_root: Option<&Path>,
) -> (Command, bool) {
    let available = probe_available();
    #[cfg(target_os = "macos")]
    if available {
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.arg("-p")
            .arg(macos_profile_for_workspace(
                cwd,
                program,
                task_workspace_root,
            ))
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
                // A recursive device bind also makes host /dev/shm writable.
                "--dev",
                "/dev",
                "--proc",
                "/proc",
            ]);
            if Path::new("/dev/shm").is_dir() {
                // Keep RAM-backed checkouts visible; only the explicit workspace
                // and Git binds below may regain write access.
                cmd.args(["--ro-bind", "/dev/shm", "/dev/shm"]);
            }
            let cwd_text = cwd.display().to_string();
            if let Some(task_workspace) = task_workspace_root {
                let workspace_canonical = canonical_or_self(task_workspace);
                let workspace_text = workspace_canonical.display().to_string();
                cmd.args(["--bind", &workspace_text, &workspace_text]);
            } else {
                cmd.args(["--bind", &cwd_text, &cwd_text]);
                if let Some(git_dir) = git_common_dir(cwd) {
                    let git_text = git_dir.display().to_string();
                    cmd.args(["--bind", &git_text, &git_text]);
                }
            }
            let temp = std::env::temp_dir();
            let temp_text = temp.display().to_string();
            cmd.args(["--bind", &temp_text, &temp_text]);
            let anchor_text = task_workspace_root
                .map(|workspace| canonical_or_self(workspace).display().to_string())
                .unwrap_or_else(|| cwd_text.clone());
            if anchor_text != temp_text && !anchor_text.starts_with(&temp_text) {
                cmd.args(["--bind", "/tmp", "/tmp"]);
            }

            let (roots, protected) =
                protection_lists_for_workspace(cwd, program, task_workspace_root);
            for entry in collect_hidden_tree(&roots, &protected) {
                let text = entry.path.display().to_string();
                match entry.kind {
                    HiddenKind::Dir => {
                        cmd.args(["--tmpfs", &text]);
                        cmd.args(["--remount-ro", &text]);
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
            let digest = format!(
                "{:x}",
                Sha256::digest(normalized.to_string_lossy().as_bytes())
            );
            let tag = &digest[..16];
            let unique = format!("{tag}.{}", std::process::id());
            let scratch = std::env::temp_dir().join(format!("tango-swarm-tmp-{unique}"));
            let _ = std::fs::create_dir_all(&scratch);
            let mut cmd = Command::new(exe);
            cmd.arg("__sandbox_exec")
                .arg("--profile")
                .arg(format!("tango.swarm.{unique}"))
                .arg("--cwd")
                .arg(cwd);
            match task_workspace_root {
                Some(task_workspace) => {
                    // Grant the AppContainer access to the exact workspace
                    // subtree plus its private temp scratch only.
                    cmd.arg("--writable").arg(task_workspace);
                    cmd.arg("--writable").arg(&scratch);
                }
                None => {
                    cmd.arg("--writable").arg(cwd);
                    cmd.arg("--writable").arg(&scratch);
                    if let Some(git_dir) = git_common_dir(cwd) {
                        cmd.arg("--writable").arg(git_dir);
                    }
                }
            }
            cmd.env("TEMP", &scratch).env("TMP", &scratch);
            cmd.arg("--").arg(program).args(args);
            return (cmd, true);
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    let _ = (available, task_workspace_root);
    let mut cmd = Command::new(program);
    cmd.args(args);
    (cmd, false)
}

/// Builds the shell command used to execute a worker task command, applying
/// an OS sandbox when available. Returns the command and whether confinement
/// was actually applied.
pub fn shell_command(command: &str, cwd: &Path) -> (Command, bool) {
    shell_command_with_optional_workspace(command, cwd, None)
}

/// Like [`shell_command`], but confines writable filesystem access to an exact
/// per-task workspace root while keeping network access denied.
pub fn shell_command_with_workspace(
    command: &str,
    cwd: &Path,
    task_workspace_root: &Path,
) -> (Command, bool) {
    shell_command_with_optional_workspace(command, cwd, Some(task_workspace_root))
}

fn shell_command_with_optional_workspace(
    command: &str,
    cwd: &Path,
    task_workspace_root: Option<&Path>,
) -> (Command, bool) {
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
            let (cmd, confined) =
                program_command_with_optional_workspace(&comspec, &args, cwd, task_workspace_root);
            if confined {
                return (cmd, true);
            }
        }
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", command]);
        let _ = (cwd, task_workspace_root);
        return (cmd, false);
    }
    #[cfg(not(windows))]
    {
        program_command_with_optional_workspace(
            "/bin/sh",
            &["-c".to_string(), command.to_string()],
            cwd,
            task_workspace_root,
        )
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

    struct WorkspaceFixture {
        runtime: PathBuf,
        workspace: PathBuf,
        sibling: PathBuf,
    }

    impl WorkspaceFixture {
        fn new(label: &str) -> Self {
            let base = std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::current_dir().unwrap())
                .join(".cache");
            let runtime = base.join(format!(
                "tango-swarm-sandbox-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let workspaces = runtime.join("workspaces");
            let workspace = workspaces.join("task-a");
            let sibling = workspaces.join("task-b");
            for dir in [&runtime.join("db"), &workspace.join("sub"), &sibling] {
                std::fs::create_dir_all(dir).unwrap();
            }
            std::fs::write(runtime.join("auth.token"), "RUNTIME_AUTH_SECRET\n").unwrap();
            std::fs::write(runtime.join("runtime.json"), "RUNTIME_META_SECRET\n").unwrap();
            std::fs::write(runtime.join("db").join("swarm.db"), "RUNTIME_DB_SECRET\n").unwrap();
            std::fs::write(sibling.join("secret.txt"), "SIBLING_SECRET\n").unwrap();
            Self {
                runtime,
                workspace,
                sibling,
            }
        }
    }

    impl Drop for WorkspaceFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.runtime);
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn contains_quoted_path(haystack: &str, path: &Path) -> bool {
        path_variants(path)
            .iter()
            .any(|variant| haystack.contains(&format!("\"{}\"", variant.display())))
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_workspace_profile_allows_exact_workspace_only_and_hides_runtime() {
        if !probe_available() {
            return;
        }
        let fixture = WorkspaceFixture::new("mac-profile");
        let (cmd, confined) = program_command_with_workspace(
            "/bin/echo",
            &["ok".to_string()],
            &fixture.workspace,
            &fixture.workspace,
        );
        assert!(confined);
        let args: Vec<String> = cmd
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args[0], "-p");
        let profile = &args[1];
        assert!(profile.contains("(version 1)(allow default)(deny network*)"));
        let write_clause_end = profile.find("(deny file-read*").unwrap_or(profile.len());
        let write_clause = &profile[..write_clause_end];
        assert!(
            contains_quoted_path(write_clause, &fixture.workspace),
            "workspace missing from write allow: {write_clause}"
        );
        assert!(
            !contains_quoted_path(write_clause, &fixture.runtime),
            "runtime root must not be writable: {write_clause}"
        );
        assert!(
            !contains_quoted_path(write_clause, &fixture.sibling),
            "sibling task must not be writable: {write_clause}"
        );
        assert!(
            !contains_quoted_path(write_clause, fixture.workspace.parent().unwrap()),
            "workspaces parent must not be writable: {write_clause}"
        );

        let sibling_denied = path_variants(&fixture.sibling).iter().any(|variant| {
            profile.contains(&format!(
                "(deny file-read* (subpath \"{}\"))",
                variant.display()
            ))
        });
        assert!(sibling_denied, "sibling read not denied: {profile}");
        let auth_denied = path_variants(&fixture.runtime.join("auth.token"))
            .iter()
            .any(|variant| {
                profile.contains(&format!(
                    "(deny file-read* (subpath \"{}\"))",
                    variant.display()
                ))
            });
        assert!(auth_denied, "runtime auth token not hidden: {profile}");
        let db_denied = path_variants(&fixture.runtime.join("db"))
            .iter()
            .any(|variant| {
                profile.contains(&format!(
                    "(deny file-read* (subpath \"{}\"))",
                    variant.display()
                ))
            });
        assert!(db_denied, "runtime db not hidden: {profile}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_workspace_sandbox_enforces_writes_and_denies_sibling_and_runtime() {
        if !probe_available() {
            return;
        }
        let fixture = WorkspaceFixture::new("mac-actual");
        let run = |script: String| {
            let (mut cmd, confined) =
                shell_command_with_workspace(&script, &fixture.workspace, &fixture.workspace);
            assert!(confined);
            cmd.current_dir(&fixture.workspace).output().unwrap()
        };

        let ok = run(
            "printf 'write-ok\\n' > allowed.txt && mkdir -p sub && printf 'ok\\n' > sub/nested.txt"
                .to_string(),
        );
        assert!(
            ok.status.success(),
            "workspace write failed: {}",
            String::from_utf8_lossy(&ok.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(fixture.workspace.join("allowed.txt"))
                .unwrap()
                .trim(),
            "write-ok"
        );
        assert!(fixture.workspace.join("sub/nested.txt").is_file());

        let sibling_write = run(format!(
            "printf 'bad\\n' > '{}'",
            fixture.sibling.join("escape.txt").display()
        ));
        assert!(!sibling_write.status.success(), "sibling write allowed");
        assert!(!fixture.sibling.join("escape.txt").exists());

        let runtime_write = run(format!(
            "printf 'bad\\n' > '{}'",
            fixture.runtime.join("escape.txt").display()
        ));
        assert!(
            !runtime_write.status.success(),
            "runtime root write allowed"
        );
        assert!(!fixture.runtime.join("escape.txt").exists());

        let sibling_read = run(format!(
            "cat '{}' >/dev/null 2>&1",
            fixture.sibling.join("secret.txt").display()
        ));
        assert!(!sibling_read.status.success(), "sibling read allowed");

        let auth_read = run(format!(
            "cat '{}' >/dev/null 2>&1",
            fixture.runtime.join("auth.token").display()
        ));
        assert!(!auth_read.status.success(), "runtime auth readable");

        let db_read = run(format!(
            "cat '{}' >/dev/null 2>&1",
            fixture.runtime.join("db").join("swarm.db").display()
        ));
        assert!(!db_read.status.success(), "runtime db readable");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_workspace_bwrap_binds_only_workspace_and_masks_siblings() {
        if !probe_available() {
            return;
        }
        let fixture = WorkspaceFixture::new("linux-args");
        let (cmd, confined) = program_command_with_workspace(
            "/bin/echo",
            &["ok".to_string()],
            &fixture.workspace,
            &fixture.workspace,
        );
        assert!(confined);
        let args: Vec<String> = cmd
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|arg| arg == "--unshare-net"));
        assert!(!args.iter().any(|arg| arg == "--dev-bind"));
        assert!(args.windows(2).any(|w| w == ["--dev", "/dev"]));
        let has_bind = |path: &Path| {
            path_variants(path).iter().any(|variant| {
                let text = variant.display().to_string();
                args.windows(3)
                    .any(|w| w[0] == "--bind" && w[1] == text && w[2] == text)
            })
        };
        assert!(
            has_bind(&fixture.workspace),
            "workspace not bound: {args:?}"
        );
        assert!(!has_bind(&fixture.runtime), "runtime root bound: {args:?}");
        assert!(!has_bind(&fixture.sibling), "sibling bound: {args:?}");
        assert!(
            !has_bind(fixture.workspace.parent().unwrap()),
            "workspaces parent bound: {args:?}"
        );
        let sibling_mask = path_variants(&fixture.sibling).iter().any(|variant| {
            let text = variant.display().to_string();
            args.windows(2).any(|w| w[0] == "--tmpfs" && w[1] == text)
        });
        assert!(sibling_mask, "sibling not masked: {args:?}");
        let auth_mask = path_variants(&fixture.runtime.join("auth.token"))
            .iter()
            .any(|variant| {
                let text = variant.display().to_string();
                args.windows(3)
                    .any(|w| w[0] == "--ro-bind" && w[1] == "/dev/null" && w[2] == text)
            });
        assert!(auth_mask, "runtime auth not masked: {args:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_workspace_sandbox_allows_workspace_write_denies_sibling_and_runtime() {
        if !probe_available() {
            return;
        }
        let fixture = WorkspaceFixture::new("linux-actual");
        let run = |script: String| {
            let (mut cmd, confined) =
                shell_command_with_workspace(&script, &fixture.workspace, &fixture.workspace);
            assert!(confined);
            cmd.current_dir(&fixture.workspace).output().unwrap()
        };
        let ok = run("printf 'write-ok\\n' > allowed.txt".to_string());
        assert!(
            ok.status.success(),
            "workspace write failed: {}",
            String::from_utf8_lossy(&ok.stderr)
        );
        assert!(fixture.workspace.join("allowed.txt").is_file());

        let sibling_write = run(format!(
            "printf 'bad\\n' > '{}'",
            fixture.sibling.join("escape.txt").display()
        ));
        assert!(!sibling_write.status.success(), "sibling write allowed");
        assert!(!fixture.sibling.join("escape.txt").exists());

        let runtime_write = run(format!(
            "printf 'bad\\n' > '{}'",
            fixture.runtime.join("escape.txt").display()
        ));
        assert!(
            !runtime_write.status.success(),
            "runtime root write allowed"
        );
        assert!(!fixture.runtime.join("escape.txt").exists());

        let auth_read = run(format!(
            "cat '{}' >/dev/null 2>&1",
            fixture.runtime.join("auth.token").display()
        ));
        assert!(!auth_read.status.success(), "runtime auth readable");
    }

    #[cfg(windows)]
    #[test]
    fn windows_workspace_wrapper_grants_workspace_only() {
        if !probe_available() {
            return;
        }
        let fixture = WorkspaceFixture::new("win-args");
        let (cmd, confined) = program_command_with_workspace(
            "cmd.exe",
            &["/C".to_string(), "echo ok".to_string()],
            &fixture.workspace,
            &fixture.workspace,
        );
        assert!(confined);
        let args: Vec<String> = cmd
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let writable: Vec<&String> = args
            .windows(2)
            .filter(|w| w[0] == "--writable")
            .map(|w| &w[1])
            .collect();
        assert!(
            writable
                .iter()
                .any(|p| Path::new(p.as_str()) == fixture.workspace),
            "workspace not granted: {args:?}"
        );
        assert!(
            !writable
                .iter()
                .any(|p| Path::new(p.as_str()) == fixture.runtime),
            "runtime root granted: {args:?}"
        );
        assert!(
            !writable
                .iter()
                .any(|p| Path::new(p.as_str()) == fixture.sibling),
            "sibling granted: {args:?}"
        );
    }
}
