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
            false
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
    let backend = "none".to_string();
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

pub fn status_json() -> Value {
    status().to_json()
}

fn git_common_dir(cwd: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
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

#[cfg(target_os = "macos")]
fn canonical_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(target_os = "macos")]
fn macos_profile(cwd: &Path) -> String {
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
    format!(
        "(version 1)(allow default)(deny network*)(deny file-write*)(allow file-write* (literal \"/dev/null\") (subpath {}))",
        allow.join(") (subpath ")
    )
}

/// Runs an executable directly inside the OS sandbox (no shell parsing), preserving argument
/// boundaries exactly — used by the native agent worker so task prompts can contain newlines.
pub fn program_command(program: &str, args: &[String], cwd: &Path) -> (Command, bool) {
    let available = probe_available();
    #[cfg(target_os = "macos")]
    if available {
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.arg("-p").arg(macos_profile(cwd)).arg(program).args(args);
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
            cmd.args(["--chdir", &cwd_text, program]).args(args);
            return (cmd, true);
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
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
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", command]);
        return (cmd, false);
    }
    #[cfg(not(windows))]
    {
        program_command("/bin/sh", &["-c".to_string(), command.to_string()], cwd)
    }
}
