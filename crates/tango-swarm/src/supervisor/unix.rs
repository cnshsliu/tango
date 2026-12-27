//! Unix process supervision: each child becomes a session/process-group leader
//! via `setsid()` and tree termination signals the whole process group.

use std::fs::OpenOptions;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};

use crate::paths::restrict_file_permissions;
use crate::supervisor::{log_paths, ExitInfo, ProcessSpec, SupervisorError};

pub(crate) struct PlatformChild {
    child: std::process::Child,
}

impl PlatformChild {
    pub(crate) fn wait(mut self) -> Result<ExitInfo, SupervisorError> {
        let status = self
            .child
            .wait()
            .map_err(|e| SupervisorError::Io(format!("wait for child: {e}")))?;
        Ok(ExitInfo {
            code: status.code(),
            signal: status.signal(),
            success: status.success(),
        })
    }
}

#[derive(Clone)]
pub(crate) struct TreeHandle {
    pgid: i32,
}

impl TreeHandle {
    pub(crate) fn terminate(&self, force: bool) -> Result<(), SupervisorError> {
        if self.pgid <= 0 {
            return Ok(());
        }
        let signal = if force {
            libc::SIGKILL
        } else {
            libc::SIGTERM
        };
        let rc = unsafe { libc::kill(-self.pgid, signal) };
        if rc == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ESRCH) => Ok(()),
            _ => Err(SupervisorError::Io(format!(
                "signal process group {}: {error}",
                self.pgid
            ))),
        }
    }
}

pub(crate) fn spawn(
    spec: &ProcessSpec,
    id: &str,
) -> Result<(PlatformChild, TreeHandle, u32, Option<String>), SupervisorError> {
    std::fs::create_dir_all(&spec.log_dir)?;
    let (stdout_path, stderr_path) = log_paths(&spec.log_dir, id);
    let open_log = |path: &std::path::Path| -> Result<std::fs::File, SupervisorError> {
        let mut opts = OpenOptions::new();
        opts.create(true).append(true).mode(0o600);
        let file = opts
            .open(path)
            .map_err(|e| SupervisorError::Io(format!("open log {}: {e}", path.display())))?;
        let _ = restrict_file_permissions(path, 0o600);
        Ok(file)
    };
    let stdout = open_log(&stdout_path)?;
    let stderr = open_log(&stderr_path)?;

    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    // Workers receive a minimal explicit environment; host secrets never leak.
    command.env_clear();
    for (key, value) in &spec.env {
        command.env(key, value);
    }
    if !spec.env.iter().any(|(key, _)| key == "PATH") {
        command.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    }
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().map_err(|e| {
        SupervisorError::Spawn(format!("spawn {}: {e}", spec.program.display()))
    })?;
    let pid = child.id();
    let boot_key = linux_boot_key(pid);
    let tree = TreeHandle {
        pgid: pid as i32,
    };
    Ok((PlatformChild { child }, tree, pid, boot_key))
}

/// On Linux, records the process start time from `/proc/<pid>/stat` as a
/// diagnostic boot key. Other Unix platforms return `None`.
fn linux_boot_key(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Field 22 (starttime) after the parenthesized comm field.
    let close_paren = stat.rfind(')')?;
    let rest = stat.get(close_paren + 2..)?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After comm: field 3 is index 0, so field 22 is index 19.
    fields.get(19).map(|value| (*value).to_string())
}
