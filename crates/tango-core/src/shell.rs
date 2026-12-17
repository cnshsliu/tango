//! Shell invocation / hook stdin / process-tree kill, mirroring src/core/shell.ts.
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub const IS_WINDOWS: bool = cfg!(windows);
pub const DETACHED: bool = !IS_WINDOWS;

/// Keep a spawned command away from the terminal, on every platform.
///
/// Children used to get `process_group(0)` only. That puts them in their own *process group* but
/// still inside Tango's *session*, so they keep the controlling terminal and can open `/dev/tty`.
/// Any command that does job control — an interactive shell (`zsh -ic …`), `ssh`, `less`, `vim`,
/// a pager — then calls `tcsetpgrp` on that terminal and makes **itself** the foreground group.
/// When it exits the foreground group points at a dead group, and the TUI's next read of stdin
/// raises SIGTTIN, which stops it (and its whole process group, `tango serve` included) with no
/// key pressed: the shell reports `suspended (tty input)`.
///
/// `setsid()` starts the child in a new session with **no controlling terminal** (verified: the
/// child then gets ENXIO from `open("/dev/tty")`), so it cannot move the terminal's foreground
/// group no matter what it runs. Its stdin/stdout/stderr are pipes or /dev/null, so it never
/// needed the terminal in the first place. A new session also makes the group kill
/// (`kill(-pid, …)`) exact.
#[cfg(unix)]
pub fn detach_from_terminal(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    if DETACHED {
        // `setsid()` alone: it puts the child in a new session *and* a new process group, with the
        // child as leader of both — so `pgid == pid` and the group kill (`kill(-pid, …)`) still
        // works. Do NOT also call `process_group(0)`: that makes the child a process-group leader
        // first, and `setsid()` then fails with EPERM (a group leader may not create a session),
        // which would leave exactly the behaviour this function exists to remove.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
}

/// On Windows there is no `setsid()`; the equivalent isolation is the `DETACHED_PROCESS`
/// creation flag: the child gets no console of its own and cannot attach to the caller's
/// console, so it can neither become a foreground group nor raise `SIGTTIN` on it. Without
/// the flag the child inherits the parent's console handle and `GetConsoleWindow` answers
/// non-zero even though stdin is `Stdio::null()` — which is exactly what the CI probe saw.
#[cfg(not(unix))]
pub fn detach_from_terminal(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    // CREATE_NO_WINDOW (0x08000000): no console window for the child either; DETACHED_PROCESS
    // (0x00000008) would leave stdout/stderr unusable when they are not redirected, and every
    // call site here redirects both, so NO_WINDOW is the safer of the two.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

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

// ---------- output pipes that a background descendant may hold open ----------

/// A command's output pipe with a non-blocking readiness probe: `Some(n)` bytes are waiting,
/// `Some(0)` it is open and idle, `None` every writer is gone (EOF).
pub struct Pipe<R> {
    pub read: R,
    pub ready: Box<dyn FnMut(&mut R) -> Option<usize> + Send>,
}

/// Read what arrives without ever blocking in `read`, so `stop` is honored between polls.
///
/// A command ending in `&` leaves a background descendant holding the pipe's write end: EOF
/// never comes while it lives. Blocking readers then hold the caller until it exits (or leak,
/// when the caller moves on). This is the Windows pattern the Unix `poll(2)` loop already uses —
/// Microsoft's guidance for a synchronous pipe handle is to ask `PeekNamedPipe` what is buffered
/// and read only that: the call "always returns immediately", and it works on the read end of
/// an anonymous pipe. `CancelSynchronousIo` was the alternative: it is racy on a thread one does
/// not own the I/O of, so it is not used here.
pub fn drain_pipes<R: std::io::Read>(
    pipes: Vec<Pipe<R>>,
    stop: &AtomicBool,
    mut sink: impl FnMut(&str),
) {
    let mut live: Vec<Option<Pipe<R>>> = pipes.into_iter().map(Some).collect();
    let mut buf = [0u8; 8192];
    while live.iter().any(Option::is_some) {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let mut busy = false;
        for slot in live.iter_mut() {
            let Some(pipe) = slot.as_mut() else { continue };
            let ended = match (pipe.ready)(&mut pipe.read) {
                // no writer is left: EOF, the pipe is finished
                None => true,
                Some(0) => false,
                Some(n) => {
                    // only what is buffered is asked for, so this read cannot block
                    let n = n.min(buf.len());
                    match pipe.read.read(&mut buf[..n]) {
                        Ok(0) => true,
                        Ok(k) => {
                            busy = true;
                            sink(&String::from_utf8_lossy(&buf[..k]));
                            false
                        }
                        Err(_) => true,
                    }
                }
            };
            if ended {
                *slot = None;
            }
        }
        if !busy {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// A Windows pipe handle: the write end's buffering is asked before anything is read. The
/// handle is captured here, so the reader is the same type for stdout and stderr.
#[cfg(windows)]
pub fn windows_pipe<R: std::io::Read + Send + 'static>(
    read: R,
    handle: std::os::windows::io::RawHandle,
) -> Pipe<Box<dyn std::io::Read + Send>> {
    #[link(name = "kernel32")]
    extern "system" {
        fn PeekNamedPipe(
            pipe: std::os::windows::io::RawHandle,
            buffer: *mut u8,
            size: u32,
            read: *mut u32,
            available: *mut u32,
            left: *mut u32,
        ) -> i32;
    }
    // a raw handle is a pointer, which is not Send: it crosses to the reader as an integer
    let handle = handle as usize;
    Pipe {
        read: Box::new(read),
        ready: Box::new(move |_: &mut Box<dyn std::io::Read + Send>| {
            let mut available = 0u32;
            let ok = unsafe {
                PeekNamedPipe(
                    handle as std::os::windows::io::RawHandle,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut available,
                    std::ptr::null_mut(),
                )
            };
            // a failed peek is the pipe's end: broken once the last writer closed it
            (ok != 0).then_some(available as usize)
        }),
    }
}
