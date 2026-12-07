//! Shell invocation / hook stdin / process-tree kill, mirroring src/core/shell.ts.
use std::path::PathBuf;

pub const IS_WINDOWS: bool = cfg!(windows);
pub const DETACHED: bool = !IS_WINDOWS;

/// POSIX signal numbers (libc is a unix-only dependency; Windows uses taskkill).
pub const SIGTERM: i32 = 15;

pub struct ShellInvocation {
    pub file: String,
    pub args: Vec<String>,
}

fn powershell() -> String {
    // pwsh (7) where installed, powershell.exe (5.1) otherwise
    let probe = std::process::Command::new("pwsh")
        .arg("-NoProfile")
        .arg("-Command")
        .arg("$PSVersionTable.PSVersion.ToString()")
        .output();
    match probe {
        Ok(o) if o.status.success() => "pwsh".into(),
        _ => "powershell.exe".into(),
    }
}

pub fn shell_invocation(command: &str, sh: bool, _stdin: bool) -> ShellInvocation {
    if !IS_WINDOWS {
        return if sh {
            ShellInvocation {
                file: "sh".into(),
                args: vec!["-c".into(), command.into()],
            }
        } else {
            ShellInvocation {
                file: "/bin/bash".into(),
                args: vec!["-lc".into(), command.into()],
            }
        };
    }
    let ps = powershell();
    let legacy = !ps.to_lowercase().contains("pwsh");
    let mut args = vec![
        "-NoProfile".into(),
        "-NonInteractive".into(),
        "-ExecutionPolicy".into(),
        "Bypass".into(),
    ];
    if legacy {
        // 5.1 reads the payload from a file the env names; the command reads it itself
        args.push("-Command".into());
        args.push(format!(
            "$in = Get-Content -Raw -LiteralPath $env:TANGO_HOOK_STDIN; {command}"
        ));
    } else {
        args.push("-Command".into());
        args.push(command.into());
    }
    ShellInvocation { file: ps, args }
}

pub struct HookStdin {
    pub env: Vec<(String, String)>,
    pub payload: Option<String>,
    pub file: Option<PathBuf>,
}

pub fn hook_stdin(payload: &str) -> HookStdin {
    if !IS_WINDOWS {
        return HookStdin {
            env: Vec::new(),
            payload: Some(payload.to_string()),
            file: None,
        };
    }
    let file = std::env::temp_dir().join(format!(
        "tango-hook-stdin-{}-{:x}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::write(&file, payload);
    HookStdin {
        env: vec![(
            "TANGO_HOOK_STDIN".into(),
            file.to_string_lossy().to_string(),
        )],
        payload: None,
        file: Some(file),
    }
}

pub fn kill_process_tree_sig(pid: u32, sig: i32) {
    if pid <= 1 {
        return;
    }
    if IS_WINDOWS {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .output();
        return;
    }
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), sig);
    }
    #[cfg(not(unix))]
    let _ = (pid, sig);
}

pub fn kill_process_tree(pid: u32) {
    if pid <= 1 {
        return;
    }
    if IS_WINDOWS {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .output();
        return;
    }
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}
