//! Shell invocation / hook stdin / process-tree kill, mirroring src/core/shell.ts.
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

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

#[cfg(windows)]
pub fn windows_pipe<R: std::os::windows::io::AsRawHandle + std::io::Read>(
    read: R,
) -> Pipe<R> {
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
    Pipe {
        read,
        ready: Box::new(|r: &mut R| {
            let mut available = 0u32;
            let ok = unsafe {
                PeekNamedPipe(
                    r.as_raw_handle(),
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut available,
                    std::ptr::null_mut(),
                )
            };
            // a failed peek is the pipe's end: broken pipe once the last writer closed it
            (ok != 0).then_some(available as usize)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::{mpsc, Mutex};

    /// Bytes behind a cursor: what is left is waiting, then either EOF or an idle open end.
    fn ready(eof: bool) -> Box<dyn FnMut(&mut Cursor<&'static [u8]>) -> Option<usize> + Send> {
        Box::new(move |r| {
            let left = r.get_ref().len() - r.position() as usize;
            match (left, eof) {
                (0, false) => Some(0),
                (0, true) => None,
                (n, _) => Some(n.min(4)),
            }
        })
    }

    /// A descendant that keeps the write end open: the reader must stop when told, not at EOF.
    #[test]
    fn a_pipe_nobody_closes_does_not_hold_the_reader() {
        let (tx, rx) = mpsc::channel();
        let stop = AtomicBool::new(false);
        let text = Mutex::new(String::new());
        let pipe = Pipe {
            read: Cursor::new(&b"watcher-started"[..]),
            ready: Box::new(move |r| {
                let left = r.get_ref().len() - r.position() as usize;
                if left == 0 {
                    let _ = tx.send(());
                    Some(0) // open and idle, forever
                } else {
                    Some(left)
                }
            }),
        };
        std::thread::scope(|scope| {
            let (t, flag) = (&text, &stop);
            scope.spawn(move || {
                drain_pipes(vec![pipe], flag, |s| t.lock().unwrap().push_str(s));
            });
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            flag.store(true, Ordering::Relaxed);
        });
        assert_eq!(*text.lock().unwrap(), "watcher-started");
    }

    /// Two pipes that reach EOF: both are read in order each and the loop ends by itself.
    #[test]
    fn pipes_that_reach_eof_end_the_reader() {
        let stop = AtomicBool::new(false);
        let text = Mutex::new(String::new());
        let t0 = std::time::Instant::now();
        let pipes = vec![
            Pipe { read: Cursor::new(&b"STDOUT"[..]), ready: ready(true) },
            Pipe { read: Cursor::new(&b"stderr"[..]), ready: ready(true) },
        ];
        drain_pipes(pipes, &stop, |s| text.lock().unwrap().push_str(s));
        assert!(t0.elapsed() < Duration::from_secs(3));
        let got = text.into_inner().unwrap();
        // what one pipe printed stays in order; the two pipes interleave at read granularity
        // (stdout is the upper-case text, stderr the lower-case one)
        assert_eq!(got.chars().filter(char::is_ascii_uppercase).collect::<String>(), "STDOUT");
        assert_eq!(got.chars().filter(char::is_ascii_lowercase).collect::<String>(), "stderr");
    }
}
