//! Built-in file/search/shell tools. Mirrors src/core/tools/{fs,search,bash}.ts (foreground bash;
//! background process management lands with M4b). Outputs are byte-identical to the TS tools.
use crate::env_file::child_env_at;
use crate::shell::{kill_process_tree, shell_invocation};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const MAX_OUTPUT: usize = 50_000;

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}\n…[truncated {} chars]", s.chars().count() - max)
}

pub fn text(s: String) -> Value {
    json!({"content":[{"type":"text","text":s}]})
}
pub fn error(s: String) -> Value {
    json!({"content":[{"type":"text","text":s}],"isError":true})
}

/// Node-style io error text so tool output is byte-identical to the TS tools.
pub(crate) fn node_err(e: &std::io::Error, op: &str, path: &str) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => format!("ENOENT: no such file or directory, {op} '{path}'"),
        std::io::ErrorKind::PermissionDenied => format!("EACCES: permission denied, {op} '{path}'"),
        _ => e.to_string(),
    }
}

fn resolve(cwd: &str, p: &str) -> PathBuf {
    crate::jsstr::js_resolve(cwd, p)
}

const IMAGE_MIME: &[(&str, &str)] = &[
    (".png", "image/png"),
    (".jpg", "image/jpeg"),
    (".jpeg", "image/jpeg"),
    (".gif", "image/gif"),
    (".webp", "image/webp"),
];

pub fn read_tool(cwd: &str, path: &str, offset: usize, limit: usize) -> Value {
    let p = resolve(cwd, path);
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    if let Some((_, mime)) = IMAGE_MIME.iter().find(|(e, _)| *e == ext) {
        return match std::fs::read(&p) {
            Ok(bytes) => {
                use base64_encode::Encode;
                json!({"content":[{"type":"image","mimeType":mime,"data":bytes.encode_base64(),"path":p.to_string_lossy()}]})
            }
            Err(e) => error(format!(
                "read failed: {}",
                node_err(&e, "open", &p.to_string_lossy())
            )),
        };
    }
    match std::fs::read_to_string(&p) {
        Ok(src) => {
            let lines: Vec<&str> = src.split('\n').collect();
            let start = offset.saturating_sub(1);
            let slice: Vec<&str> = lines.iter().skip(start).take(limit).copied().collect();
            let body: Vec<String> = slice
                .iter()
                .enumerate()
                .map(|(i, l)| format!("{:>5}  {l}", offset + i))
                .collect();
            let more = if lines.len() > start + limit {
                format!("\n…[{} more lines]", lines.len() - (start + limit))
            } else {
                String::new()
            };
            text(truncate(&(body.join("\n") + &more), MAX_OUTPUT))
        }
        Err(e) => error(format!(
            "read failed: {}",
            node_err(&e, "open", &p.to_string_lossy())
        )),
    }
}

pub(crate) mod base64_encode {
    pub trait Encode {
        fn encode_base64(&self) -> String;
    }
    impl Encode for Vec<u8> {
        fn encode_base64(&self) -> String {
            const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::new();
            for c in self.chunks(3) {
                let b = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
                let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
                out.push(T[(n >> 18 & 63) as usize] as char);
                out.push(T[(n >> 12 & 63) as usize] as char);
                out.push(if c.len() > 1 {
                    T[(n >> 6 & 63) as usize] as char
                } else {
                    '='
                });
                out.push(if c.len() > 2 {
                    T[(n & 63) as usize] as char
                } else {
                    '='
                });
            }
            out
        }
    }
}

pub fn write_tool(cwd: &str, path: &str, content: &str) -> Value {
    let p = resolve(cwd, path);
    if let Some(parent) = p.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return error(format!(
                "write failed: {}",
                node_err(&e, "mkdir", &parent.to_string_lossy())
            ));
        }
    }
    match std::fs::write(&p, content) {
        Ok(()) => text(format!(
            "wrote {} chars to {}",
            content.chars().count(),
            p.display()
        )),
        Err(e) => error(format!(
            "write failed: {}",
            node_err(&e, "open", &p.to_string_lossy())
        )),
    }
}

pub fn edit_tool(cwd: &str, path: &str, old: &str, new: &str) -> Value {
    let p = resolve(cwd, path);
    let src = match std::fs::read_to_string(&p) {
        Ok(s) => s,
        Err(e) => {
            return error(format!(
                "edit failed: {}",
                node_err(&e, "open", &p.to_string_lossy())
            ))
        }
    };
    let Some(first) = src.find(old) else {
        return error("edit failed: `old` text not found".into());
    };
    if src[first + old.len()..].contains(old) {
        return error("edit failed: `old` text matches more than once".into());
    }
    let out = format!("{}{new}{}", &src[..first], &src[first + old.len()..]);
    match std::fs::write(&p, out) {
        Ok(()) => text(format!("edited {}", p.display())),
        Err(e) => error(format!(
            "edit failed: {}",
            node_err(&e, "open", &p.to_string_lossy())
        )),
    }
}

pub struct RunOut {
    out: String,
    err: String,
    code: Option<i32>,
}

fn run(cmd: &str, args: &[String], cwd: &str) -> RunOut {
    match std::process::Command::new(cmd)
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
    {
        Ok(o) => RunOut {
            out: String::from_utf8_lossy(&o.stdout).to_string(),
            err: String::from_utf8_lossy(&o.stderr).to_string(),
            code: o.status.code(),
        },
        Err(e) => RunOut {
            out: String::new(),
            err: e.to_string(),
            code: Some(-1),
        },
    }
}

fn has_rg() -> bool {
    std::process::Command::new("rg")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn search_outcome(tool: &str, r: &RunOut, empty: &str, body: impl Fn(&str) -> String) -> Value {
    let denied: Vec<&str> = r
        .err
        .split('\n')
        .filter(|l| l.contains("Operation not permitted") || l.contains("Permission denied"))
        .collect();
    let other: Vec<&str> = r
        .err
        .split('\n')
        .filter(|l| !l.trim().is_empty() && !denied.contains(l))
        .collect();
    let note = if denied.is_empty() {
        String::new()
    } else {
        format!(
            "\n[skipped {} unreadable path{} (no permission)]",
            denied.len(),
            if denied.len() > 1 { "s" } else { "" }
        )
    };
    if !r.out.trim().is_empty() {
        return text(body(&r.out) + &note);
    }
    if r.code == Some(0) || r.code == Some(1) || (r.code == Some(2) && other.is_empty()) {
        return text(empty.to_string() + &note);
    }
    let why = if other.is_empty() {
        r.err.clone()
    } else {
        other.join("\n")
    };
    error(format!(
        "{tool} failed: {}",
        why.trim().chars().take(2000).collect::<String>()
    ))
}

fn limit_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.trim_end().split('\n').collect();
    if lines.len() > n {
        format!(
            "{}\n…[{} more lines]",
            lines[..n].join("\n"),
            lines.len() - n
        )
    } else {
        lines.join("\n")
    }
}

pub fn grep_tool(
    cwd: &str,
    pattern: &str,
    path: &str,
    glob: Option<&str>,
    ignore_case: bool,
    limit: usize,
) -> Value {
    let rg = has_rg();
    let mut args: Vec<String> = if rg {
        vec![
            "-n".into(),
            "--no-heading".into(),
            "--color".into(),
            "never".into(),
            "-M".into(),
            "300".into(),
        ]
    } else {
        vec![
            "-rnE".into(),
            "--exclude-dir=node_modules".into(),
            "--exclude-dir=.git".into(),
        ]
    };
    if ignore_case {
        args.push("-i".into());
    }
    if let Some(g) = glob {
        args.push(if rg { "-g".into() } else { "--include".into() });
        args.push(g.into());
    }
    args.push("-e".into());
    args.push(pattern.into());
    args.push(path.into());
    let r = run(if rg { "rg" } else { "grep" }, &args, cwd);
    search_outcome("grep", &r, "no matches", |out| {
        truncate(&limit_lines(out, limit), MAX_OUTPUT)
    })
}

pub fn find_tool(cwd: &str, pattern: &str, path: &str, limit: usize) -> Value {
    let rg = has_rg();
    let r = if rg {
        run(
            "rg",
            &[
                "--files".into(),
                "--color".into(),
                "never".into(),
                "-g".into(),
                pattern.into(),
            ],
            &resolve(cwd, path).to_string_lossy(),
        )
    } else {
        let name = pattern.rsplit('/').next().unwrap_or(pattern);
        run(
            "find",
            &[
                path.into(),
                "-path".into(),
                "*/node_modules".into(),
                "-prune".into(),
                "-o".into(),
                "-path".into(),
                "*/.git".into(),
                "-prune".into(),
                "-o".into(),
                "-type".into(),
                "f".into(),
                "-name".into(),
                name.into(),
                "-print".into(),
            ],
            cwd,
        )
    };
    search_outcome("find", &r, "no files found", |out| {
        let mut lines: Vec<&str> = out.trim_end().split('\n').collect();
        lines.sort();
        truncate(&limit_lines(&lines.join("\n"), limit), MAX_OUTPUT)
    })
}

pub fn ls_tool(cwd: &str, path: &str) -> Value {
    let dir = resolve(cwd, path);
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) => {
            return error(format!(
                "ls failed: {}",
                node_err(&e, "scandir", &dir.to_string_lossy())
            ))
        }
    };
    let mut names: Vec<String> = rd
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    let mut lines: Vec<String> = Vec::new();
    for n in names.iter().take(1000) {
        match std::fs::metadata(dir.join(n)) {
            Ok(m) => lines.push(if m.is_dir() {
                format!("{n}/")
            } else {
                format!("{n}  {}B", m.len())
            }),
            Err(_) => lines.push(format!("{n}  (unreadable)")),
        }
    }
    if names.len() > 1000 {
        lines.push(format!("…[{} more entries]", names.len() - 1000));
    }
    text(if lines.is_empty() {
        "(empty directory)".into()
    } else {
        lines.join("\n")
    })
}

/// Foreground bash. `abort` (an interrupt) kills the process group at once and the output ends
/// with `[interrupted]` instead of a meaningless `[exit null]` — mirrors src/core/tools/bash.ts.
pub fn bash_tool(cwd: &str, command: &str, timeout_secs: f64) -> Value {
    bash_tool_abortable(cwd, command, timeout_secs, None)
}

pub fn bash_tool_abortable(
    cwd: &str,
    command: &str,
    timeout_secs: f64,
    abort: Option<&Arc<AtomicBool>>,
) -> Value {
    bash_tool_until(cwd, command, timeout_secs, abort, None)
}

/// Foreground bash with a deadline from outside: the turn's time budget (`waitGuard`).
/// `deadline` is an `Instant` the call must not run past, whatever `timeout` it asked for;
/// the command is killed there and the output says so, so the model knows the turn is ending
/// and why — and does not start another hour-long call.
pub fn bash_tool_until(
    cwd: &str,
    command: &str,
    timeout_secs: f64,
    abort: Option<&Arc<AtomicBool>>,
    deadline: Option<std::time::Instant>,
) -> Value {
    bash_tool_until_with_env(cwd, command, timeout_secs, abort, deadline, &BTreeMap::new())
}

/// [`bash_tool_until`] with per-agent extra environment layered over the env files. The caller
/// (the task agent's Toolset) owns the map; this process's own environment is never mutated.
pub fn bash_tool_until_with_env(
    cwd: &str,
    command: &str,
    timeout_secs: f64,
    abort: Option<&Arc<AtomicBool>>,
    deadline: Option<std::time::Instant>,
    extra_env: &BTreeMap<String, String>,
) -> Value {
    let inv = shell_invocation(command, false, false);
    let mut cmd = std::process::Command::new(&inv.file);
    cmd.args(&inv.args)
        .current_dir(cwd)
        .envs(child_env_at(cwd, extra_env))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // No controlling terminal: a command that does job control (`zsh -ic`, `ssh`, `less`) must
    // not be able to move the TUI's foreground group (see `shell::detach_from_terminal`).
    crate::shell::detach_from_terminal(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let why = if Path::new(cwd).exists() {
                format!("cannot run command: {e}")
            } else {
                format!("cannot run command: cwd does not exist: {cwd}")
            };
            return error(why);
        }
    };
    let out = Arc::new(Mutex::new(String::new()));
    let reader_stop = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();
    #[cfg(unix)]
    {
        // one poll loop over both pipes keeps arrival order (two reader threads race)
        use std::os::unix::io::AsRawFd;
        let so = child.stdout.take();
        let se = child.stderr.take();
        let o = out.clone();
        let stop = reader_stop.clone();
        readers.push(std::thread::spawn(move || {
            let mut fds: Vec<(i32, bool)> = Vec::new();
            if let Some(f) = &so {
                fds.push((f.as_raw_fd(), false));
            }
            if let Some(f) = &se {
                fds.push((f.as_raw_fd(), false));
            }
            for (fd, _) in &fds {
                unsafe {
                    let fl = libc::fcntl(*fd, libc::F_GETFL);
                    libc::fcntl(*fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
                }
            }
            let mut buf = [0u8; 8192];
            loop {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let mut pf: Vec<libc::pollfd> = fds
                    .iter()
                    .filter(|(_, done)| !done)
                    .map(|(fd, _)| libc::pollfd {
                        fd: *fd,
                        events: libc::POLLIN,
                        revents: 0,
                    })
                    .collect();
                if pf.is_empty() {
                    break;
                }
                let r = unsafe { libc::poll(pf.as_mut_ptr(), pf.len() as libc::nfds_t, 50) };
                if r < 0 {
                    break;
                }
                let mut any = false;
                for p in pf.iter() {
                    if p.revents & (libc::POLLIN | libc::POLLHUP) == 0 {
                        continue;
                    }
                    let n = unsafe {
                        libc::read(p.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len())
                    };
                    if n > 0 {
                        any = true;
                        o.lock()
                            .unwrap()
                            .push_str(&String::from_utf8_lossy(&buf[..n as usize]));
                    } else if n == 0
                        || (n < 0
                            && std::io::Error::last_os_error().raw_os_error() != Some(libc::EAGAIN))
                    {
                        if let Some(entry) = fds.iter_mut().find(|(fd, _)| *fd == p.fd) {
                            entry.1 = true;
                        }
                    }
                }
                if !any && r == 0 {
                    continue;
                }
            }
            drop(so);
            drop(se);
        }));
    }
    #[cfg(not(unix))]
    {
        // the same loop as Unix, on PeekNamedPipe: nothing blocks, so reader_stop is honored
        // and a background descendant holding the pipes can neither hold the result nor leak
        // the reader
        use crate::shell::{drain_pipes, windows_pipe, Pipe};
        use std::os::windows::io::AsRawHandle;
        let peek = |p: std::process::ChildStdout| {
            let handle = p.as_raw_handle();
            windows_pipe(p, handle)
        };
        let pipes: Vec<Pipe<Box<dyn std::io::Read + Send>>> = [
            child.stdout.take().map(peek),
            child.stderr.take().map(|p: std::process::ChildStderr| {
                let handle = p.as_raw_handle();
                windows_pipe(p, handle)
            }),
        ]
        .into_iter()
        .flatten()
        .collect();
        let o = out.clone();
        let stop = reader_stop.clone();
        readers.push(std::thread::spawn(move || {
            drain_pipes(pipes, &stop, |text| {
                o.lock().unwrap().push_str(text);
            });
        }));
    }
    let start = std::time::Instant::now();
    let mut killed = false;
    let mut interrupted = false;
    let mut budget_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                // an interrupt (Ctrl+C) reaches a running command: kill the group at once
                if abort.is_some_and(|a| a.load(Ordering::Relaxed)) {
                    interrupted = true;
                    kill_process_tree(child.id());
                    let _ = child.wait();
                    break None;
                }
                // the turn's time budget ran out while this ran: same kill, its own line
                if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                    budget_out = true;
                    kill_process_tree(child.id());
                    let _ = child.wait();
                    break None;
                }
                if start.elapsed() >= Duration::from_secs_f64(timeout_secs) {
                    kill_process_tree(child.id());
                    killed = true;
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break None,
        }
    };
    // The direct child is the foreground command. A command ending in `&` can leave a
    // background descendant holding our pipes open, so EOF may not arrive for minutes or
    // ever. Drain output already in flight briefly, then stop the readers instead of
    // joining them until the background command exits. This bound also covers a killed
    // child whose grandchild escaped the process-group kill.
    // The same drain on a timeout or an interrupt: the group is dead, so what the command
    // wrote before the kill is in the pipes and is still reported.
    {
        let drain_deadline = std::time::Instant::now() + Duration::from_millis(100);
        while std::time::Instant::now() < drain_deadline && readers.iter().any(|r| !r.is_finished())
        {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    reader_stop.store(true, Ordering::Relaxed);
    for r in readers {
        // the poll loops observe reader_stop: within 50 ms on Unix, 5 ms on Windows
        let _ = r.join();
    }
    let mut body = out.lock().unwrap().clone();
    if killed {
        body += &format!("\n[killed after {timeout_secs}s]");
    }
    if budget_out {
        body += "\n[killed: the turn's time budget ran out (waitGuard.turnMinutes) — the turn ends here; run long waits as background: true]";
    }
    if interrupted {}
    let body = truncate(body.trim_end(), MAX_OUTPUT);
    let code = status.and_then(|s| s.code());
    let tail_note = if interrupted {
        "\n[interrupted]".to_string()
    } else if code == Some(0) {
        String::new()
    } else {
        format!(
            "\n[exit {}]",
            code.map(|c| c.to_string()).unwrap_or_else(|| "null".into())
        )
    };
    let is_error = code != Some(0);
    json!({"content":[{"type":"text","text":format!("{body}{tail_note}")}],"isError":is_error})
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tango-tools-rs-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    #[test]
    fn read_numbered_and_edit_unique() {
        let d = tmp("read");
        std::fs::write(d.join("a.txt"), "l1\nl2\nl3\n").unwrap();
        let r = read_tool(&d.to_string_lossy(), "a.txt", 1, 2);
        assert_eq!(
            r["content"][0]["text"],
            "    1  l1\n    2  l2\n…[2 more lines]"
        );
        assert!(edit_tool(&d.to_string_lossy(), "a.txt", "l2", "L2")
            .get("isError")
            .is_none());
        assert_eq!(
            std::fs::read_to_string(d.join("a.txt")).unwrap(),
            "l1\nL2\nl3\n"
        );
        assert!(edit_tool(&d.to_string_lossy(), "a.txt", "l1", "x")
            .get("isError")
            .is_none());
        std::fs::write(d.join("b.txt"), "dup\ndup\n").unwrap();
        assert_eq!(
            edit_tool(&d.to_string_lossy(), "b.txt", "dup", "x")["content"][0]["text"],
            "edit failed: `old` text matches more than once"
        );
        assert_eq!(
            edit_tool(&d.to_string_lossy(), "b.txt", "nope", "x")["content"][0]["text"],
            "edit failed: `old` text not found"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn write_creates_dirs_and_ls_sizes() {
        let d = tmp("write");
        write_tool(&d.to_string_lossy(), "sub/deep/f.txt", "hello");
        assert_eq!(
            std::fs::read_to_string(d.join("sub/deep/f.txt")).unwrap(),
            "hello"
        );
        let l = ls_tool(&d.to_string_lossy(), ".");
        assert!(l["content"][0]["text"].as_str().unwrap().contains("sub/"));
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn bash_children_cannot_reach_the_terminal() {
        // A bash-tool child must live in its own session with no controlling terminal. If it
        // keeps the terminal, a command that does job control (`zsh -ic …`, `ssh`, `less`) can
        // make itself the foreground group; when it exits, the TUI's next stdin read raises
        // SIGTTIN and the whole group stops — "suspended (tty input)" with no key pressed.
        // The cwd is this test's own directory, not /tmp: Windows runners have no /tmp and
        // the child reports "cwd does not exist" there.
        let d = tmp("tty-child");
        let script = if cfg!(unix) {
            // the session/leader check is Unix: the child must be a session and process-group
            // leader, and Python on Windows has neither os.getsid nor a meaningful getsid
            "python3 -c \"import os,sys\ntry:\n    fd=os.open('/dev/tty',os.O_RDWR)\n    print('TTY_REACHABLE')\n    os.close(fd)\nexcept OSError as e:\n    print('NO_TTY', e.errno)\nprint('SID', os.getsid(0), 'PID', os.getpid(), 'PGRP', os.getpgrp())\""
        } else {
            // Windows: the session isolation is setsid(), which does not exist here; what
            // still holds is that the child does not inherit a console input to grab.
            // The bash tool runs the command through PowerShell on this platform, so the
            // probe is PowerShell too (no nested quoting games). `Console.IsInputRedirected`
            // is a *static* property: `[Console]::In.IsInputRedirected` is a membership
            // access on a TextReader, PowerShell evaluates it to $null and the probe would
            // answer TTY_REACHABLE every time. PowerShell cannot pipe an `if` statement
            // either (`An empty pipe element is not allowed`), so branch into a variable.
            // The answer goes to a file the test reads, not to the tool's stdout: the tool
            // appends the shell's own banners (profile, version) around the child's output,
            // and a `contains` check would pass even when the probe printed nothing.
            // A missing or TTY_REACHABLE answer is a failure, exactly as an empty one would be.
            "$r = if ([Console]::IsInputRedirected) { 'NO_TTY' } else { 'TTY_REACHABLE' }; Set-Content -LiteralPath .\\tty-probe.txt -NoNewline -Value $r"
        };
        let out = bash_tool(&d.to_string_lossy(), script, 30.0);
        #[cfg(not(windows))]
        let text = out["content"][0]["text"].as_str().unwrap_or("").to_string();
        #[cfg(windows)]
        let text = {
            // the probe's own answer, not the tool's stdout: a `contains` check on the tool's
            // output would pass even when the probe printed nothing at all
            let answer = std::fs::read_to_string(d.join("tty-probe.txt")).unwrap_or_else(|e| {
                panic!(
                    "the PowerShell probe wrote no answer ({e}); tool output was {}",
                    out["content"][0]["text"]
                )
            });
            format!("{answer} (probe file; tool output: {})", out["content"][0]["text"])
        };
        assert!(
            text.contains("NO_TTY"),
            "bash child reached the controlling terminal: {text}"
        );
        #[cfg(unix)]
        {
            let field = |name: &str| -> String {
                text.split(&format!("{name} "))
                    .nth(1)
                    .and_then(|s| s.split_whitespace().next())
                    .unwrap_or_else(|| panic!("no {name} in output: {text}"))
                    .to_string()
            };
            let (sid, pid, pgrp) = (field("SID"), field("PID"), field("PGRP"));
            // New session, and leader of its own process group, so `kill(-pid, …)` still kills the tree.
            assert_eq!(sid, pid, "child is not a session leader: {text}");
            assert_eq!(pgrp, pid, "child is not its own process-group leader: {text}");
        }
    }

    #[test]
    fn bash_exit_and_output() {
        let d = tmp("bash");
        let r = bash_tool(&d.to_string_lossy(), "echo hi", 10.0);
        assert_eq!(r["content"][0]["text"], "hi");
        assert_eq!(r["isError"], false);
        let r2 = bash_tool(&d.to_string_lossy(), "exit 3", 10.0);
        assert_eq!(r2["isError"], true);
        assert!(r2["content"][0]["text"]
            .as_str()
            .unwrap()
            .ends_with("[exit 3]"));
        let _ = std::fs::remove_dir_all(&d);
    }
    /// A deadline from outside ends the call whatever timeout it asked for, and says why.
    #[test]
    #[cfg(unix)]
    fn a_deadline_ends_the_call_and_says_why() {
        let d = tmp("bash-deadline");
        let t0 = std::time::Instant::now();
        // long enough that a login shell has started and printed its first line while the rest
        // of the suite runs in parallel on a small CI runner: 600 ms and then 2 s both cut
        // before `echo before` there, and the test read an empty output. Still far shorter
        // than the 30 s sleep, which is what the deadline is for.
        let r = bash_tool_until(
            &d.to_string_lossy(),
            "echo before; sleep 30",
            600.0,
            None,
            Some(std::time::Instant::now() + Duration::from_secs(5)),
        );
        let took = t0.elapsed();
        assert!(took < Duration::from_secs(20), "the deadline cut it short: {took:?}");
        let text = r["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("before"), "{text}");
        assert!(text.contains("time budget ran out"), "{text}");
        assert!(text.contains("background: true"), "and where a long wait belongs: {text}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    #[cfg(unix)]
    fn bash_background_child_does_not_hold_the_result_open() {
        let d = tmp("bash-background");
        let t0 = std::time::Instant::now();
        let r = bash_tool(
            &d.to_string_lossy(),
            "sh -c 'echo refresh-failed >&2; exec sleep 8' & echo watcher-started",
            20.0,
        );
        assert!(
            // the descendant sleeps 8s: well under that is "not held", with room for a loaded
            // machine (a login shell's startup is part of the measured time)
            t0.elapsed() < Duration::from_secs(5),
            "the foreground shell exited; its background child must not hold the tool result open"
        );
        let text = r["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("watcher-started"), "{text}");
        assert!(text.contains("refresh-failed"), "{text}");
        assert_eq!(r["isError"], false);
        let _ = std::fs::remove_dir_all(&d);
    }
    /// The Windows reader (PeekNamedPipe): the shell exits after starting a raw background
    /// process that keeps both pipes; the result must not wait for it and keeps the stderr.
    #[test]
    #[cfg(windows)]
    fn bash_background_child_does_not_hold_the_result_open() {
        let d = tmp("bash-background");
        let t0 = std::time::Instant::now();
        let r = bash_tool(
            &d.to_string_lossy(),
            "Start-Process -NoNewWindow ping.exe -ArgumentList '-n','9','127.0.0.1' | Out-Null; Write-Output watcher-started; [Console]::Error.WriteLine('refresh-failed')",
            20.0,
        );
        assert!(
            t0.elapsed() < Duration::from_secs(6),
            "the foreground shell exited; its background child must not hold the tool result open"
        );
        let text = r["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("watcher-started"), "{text}");
        assert!(text.contains("refresh-failed"), "{text}");
        assert_eq!(r["isError"], false);
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn bash_interrupted() {
        let d = tmp("bash-int");
        let abort = Arc::new(AtomicBool::new(true));
        let t0 = std::time::Instant::now();
        let r = bash_tool_abortable(&d.to_string_lossy(), "sleep 30", 60.0, Some(&abort));
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "an abort must not wait for the command"
        );
        let text = r["content"][0]["text"].as_str().unwrap();
        assert!(text.ends_with("[interrupted]"), "{text}");
        assert!(!text.contains("exit"), "{text}");
        assert_eq!(r["isError"], true);
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    #[cfg(unix)]
    fn bash_interrupt_kills_a_background_loop_and_its_children() {
        let d = tmp("bash-int-group");
        let abort = Arc::new(AtomicBool::new(false));
        let in_child = abort.clone();
        let cwd = d.to_string_lossy().into_owned();
        // each round starts a child that would live 5 s on its own, records its pid, and waits
        let handle = std::thread::spawn(move || {
            bash_tool_abortable(
                &cwd,
                "(for i in $(seq 1 100); do echo \"$i\" >> beats; sleep 5 & echo $! > child.pid; wait $!; done) & echo $! > watcher.pid; wait",
                60.0,
                Some(&in_child),
            )
        });
        // a live process id from a file; None until it is there and parses
        let pid_of = |name: &str| -> Option<i32> {
            std::fs::read_to_string(d.join(name))
                .ok()?
                .trim()
                .parse::<i32>()
                .ok()
                .filter(|p| *p > 1)
        };
        let alive = |pid: i32| unsafe { libc::kill(pid, 0) } == 0;
        // the loop is running and its current child is the 5 s sleep
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let (watcher, child) = loop {
            match (pid_of("watcher.pid"), pid_of("child.pid")) {
                (Some(w), Some(c)) if alive(w) && alive(c) => break (w, c),
                _ => {}
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the watcher and its child never started"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(
            std::fs::read_to_string(d.join("beats")).unwrap().trim() == "1",
            "still in the first round: the child recorded is the one running"
        );
        abort.store(true, Ordering::Relaxed);
        let started = std::time::Instant::now();
        let r = handle.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(r["content"][0]["text"]
            .as_str()
            .unwrap()
            .ends_with("[interrupted]"));
        // the outer loop and the child it is running are both dead well before the 5 s sleep
        // would have ended by itself
        let deadline = std::time::Instant::now() + Duration::from_millis(1500);
        while (alive(watcher) || alive(child)) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!alive(watcher), "the background watcher {watcher} is still alive");
        assert!(
            !alive(child),
            "the loop's current child {child} is still alive: the interrupt killed only the outer loop"
        );
        let stopped = std::fs::read_to_string(d.join("beats")).unwrap();
        std::thread::sleep(Duration::from_millis(350));
        assert_eq!(
            std::fs::read_to_string(d.join("beats")).unwrap(),
            stopped,
            "the outer for is still running after Ctrl+C"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn truncate_and_limit_lines() {
        assert_eq!(truncate("abc", 2), "ab\n…[truncated 1 chars]");
        assert_eq!(limit_lines("a\nb\nc", 2), "a\nb\n…[1 more lines]");
    }
}

// ---------- background process tools + diff (M4b) ----------
use crate::processes as procs;

pub fn process_logs_tool(id: &str, lines: usize) -> Value {
    match procs::get_process(id) {
        None => error(format!(
            "no background process \"{id}\"; process_list shows the ids"
        )),
        Some(p) => {
            let body = procs::tail(&p, lines);
            text(truncate(
                &format!(
                    "{}\n{}",
                    procs::describe(&p),
                    if body.is_empty() {
                        "(no output yet)".to_string()
                    } else {
                        body
                    }
                ),
                MAX_OUTPUT,
            ))
        }
    }
}

pub fn process_stop_tool(id: &str) -> Value {
    match procs::get_process(id) {
        None => error(format!(
            "no background process \"{id}\"; process_list shows the ids"
        )),
        Some(p) => {
            if p.done {
                return text(format!("already finished: {}", procs::describe(&p)));
            }
            procs::stop_process(id, 3000);
            let p2 = procs::get_process(id).unwrap_or(p);
            text(
                format!(
                    "stopped: {}\n{}",
                    procs::describe(&p2),
                    procs::tail(&p2, 10)
                )
                .trim_end()
                .to_string(),
            )
        }
    }
}

pub fn process_list_tool() -> Value {
    let all = procs::list_processes();
    text(if all.is_empty() {
        "no background processes".into()
    } else {
        all.iter()
            .map(procs::describe)
            .collect::<Vec<_>>()
            .join("\n")
    })
}

fn git(args: &[&str], cwd: &str) -> (String, String, Option<i32>) {
    match std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(o) => (
            String::from_utf8_lossy(&o.stdout).to_string(),
            String::from_utf8_lossy(&o.stderr).to_string(),
            o.status.code(),
        ),
        Err(e) => (String::new(), e.to_string(), Some(-1)),
    }
}

pub fn diff_tool(cwd: &str, paths: &[String], staged: bool) -> Value {
    let (root, _, code) = git(&["rev-parse", "--show-toplevel"], cwd);
    if code != Some(0) {
        return error("not a git repository".into());
    }
    let repo = root.trim();
    if !paths.is_empty() {
        let mut args: Vec<&str> = vec!["diff"];
        if staged {
            args.push("--cached");
        }
        args.push("--");
        let owned: Vec<String> = paths.to_vec();
        for p in &owned {
            args.push(p);
        }
        let (out, err, code) = git(&args, repo);
        if code != Some(0) {
            return error(truncate(
                &if !err.is_empty() {
                    err
                } else if !out.is_empty() {
                    out
                } else {
                    "git diff failed".into()
                },
                MAX_OUTPUT,
            ));
        }
        return text(truncate(
            &if out.is_empty() {
                "(no diff for those paths)".into()
            } else {
                out
            },
            MAX_OUTPUT,
        ));
    }
    let (st, st_err, st_code) = git(&["status", "--porcelain"], repo);
    let mut dargs: Vec<&str> = vec!["diff"];
    if staged {
        dargs.push("--cached");
    }
    dargs.push("--stat");
    let (un, un_err, un_code) = git(&dargs, repo);
    if st_code != Some(0) || un_code != Some(0) {
        return error(truncate(
            &if !st_err.is_empty() {
                st_err
            } else if !un_err.is_empty() {
                un_err
            } else {
                "git diff failed".into()
            },
            MAX_OUTPUT,
        ));
    }
    let mut parts: Vec<String> = Vec::new();
    if !un.trim().is_empty() {
        parts.push(un.trim().to_string());
    }
    if !st.trim().is_empty() {
        parts.push(format!("status:\n{}", st.trim()));
    }
    let body = parts.join("\n\n");
    text(truncate(
        &if body.is_empty() {
            "clean — nothing changed".into()
        } else {
            body
        },
        MAX_OUTPUT,
    ))
}

#[cfg(test)]
mod more_tests {
    use super::*;
    #[test]
    fn background_start_logs_stop_list() {
        let _table = crate::processes::TEST_TABLE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        crate::processes::reset();
        let id = crate::processes::start_process("echo bg-hi", ".").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let logs = process_logs_tool(&id, 50);
        assert!(logs["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("bg-hi"));
        let list = process_list_tool();
        assert!(list["content"][0]["text"].as_str().unwrap().contains(&id));
        let id2 = crate::processes::start_process("sleep 30", ".").unwrap();
        let stopped = process_stop_tool(&id2);
        assert!(stopped["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("stopped:"));
        assert!(process_logs_tool("p999", 5)["isError"] == true);
        crate::processes::reset();
    }
    /// Background bash started through the per-agent env path: the child sees the scheduled
    /// task identity and this process's environment is left untouched.
    #[cfg(unix)]
    #[test]
    fn background_bash_uses_per_agent_env_without_touching_process_env() {
        let _table = crate::processes::TEST_TABLE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        crate::processes::reset();
        let saved_name = std::env::var_os(crate::scheduler::SCHEDULED_TASK_NAME_ENV);
        let saved_sid = std::env::var_os(crate::scheduler::SCHEDULED_SESSION_ID_ENV);
        let env = crate::scheduler::scheduled_child_env("bg night", "sess-bg-7");
        let input = json!({
            "command": "printf '%s|%s' \"$TANGO_SCHEDULED_TASK_NAME\" \"$TANGO_SCHEDULED_SESSION_ID\"",
            "background": true
        });
        let r = crate::toolbox::execute_with_env("bash", &input, ".", "sess-bg-7", None, None, &env)
            .expect("bash is a built-in");
        let text = r["content"][0]["text"].as_str().unwrap_or("");
        let id = text
            .strip_prefix("started p")
            .and_then(|rest| rest.split_whitespace().next())
            .map(|n| format!("p{n}"))
            .unwrap_or_else(|| panic!("started line names the process: {text}"));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if crate::processes::get_process(&id).map(|p| p.done).unwrap_or(true) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let logs = process_logs_tool(&id, 50);
        let out = logs["content"][0]["text"].as_str().unwrap_or("");
        assert!(out.contains("bg night|sess-bg-7"), "background child env: {out}");
        assert_eq!(std::env::var_os(crate::scheduler::SCHEDULED_TASK_NAME_ENV), saved_name);
        assert_eq!(std::env::var_os(crate::scheduler::SCHEDULED_SESSION_ID_ENV), saved_sid);
        crate::processes::reset();
    }
    #[test]
    fn diff_summary_and_paths() {
        let d = std::env::temp_dir().join(format!("tango-diff-rs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let g = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&d)
                .output()
                .unwrap()
        };
        g(&["init", "-q"]);
        g(&["config", "user.email", "t@t"]);
        g(&["config", "user.name", "t"]);
        std::fs::write(d.join("a.txt"), "one\n").unwrap();
        g(&["add", "."]);
        g(&["commit", "-qm", "init"]);
        assert_eq!(
            diff_tool(&d.to_string_lossy(), &[], false)["content"][0]["text"],
            "clean — nothing changed"
        );
        std::fs::write(d.join("a.txt"), "two\n").unwrap();
        let sum = diff_tool(&d.to_string_lossy(), &[], false);
        assert!(sum["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("a.txt"));
        let full = diff_tool(&d.to_string_lossy(), &["a.txt".into()], false);
        assert!(full["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("-one"));
        assert!(full["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("+two"));
        let _ = std::fs::remove_dir_all(&d);
    }
}

// ---------- schedule + notify (M4c) ----------
use crate::scheduler;

pub fn schedule_list_tool() -> Value {
    match scheduler::load_tasks() {
        Err(e) => error(e),
        Ok(tasks) => {
            if tasks.is_empty() {
                return text("no scheduled tasks".into());
            }
            let rows: Vec<String> = tasks
                .iter()
                .map(|t| {
                    let name = t["name"].as_str().unwrap_or("");
                    let last = scheduler::last_run_at(name);
                    let when = match last {
                        Some(l) => format!(
                            "{} {}",
                            &l["ts"].as_str().unwrap_or("")
                                [..16.min(l["ts"].as_str().unwrap_or("").len())],
                            if l["ok"] == json!(true) {
                                "ok"
                            } else {
                                "FAILED"
                            }
                        ),
                        None => "never".into(),
                    };
                    format!(
                        "{} · every {}m · {} · last: {when} · cwd {}\n  {}",
                        name,
                        t["everyMinutes"],
                        t["mode"].as_str().unwrap_or("readonly"),
                        t["cwd"].as_str().unwrap_or("?"),
                        t["prompt"].as_str().unwrap_or("")
                    )
                })
                .collect();
            text(rows.join("\n") + "\n\nThey run while any tango window (or `tango serve`) is open; a task missed while tango was closed runs as soon as one is open again.")
        }
    }
}

pub fn schedule_create_tool(
    name: &str,
    every: &str,
    prompt: &str,
    mode: &str,
    cwd: &str,
    timeout_minutes: Option<f64>,
) -> Value {
    if name.trim().is_empty() || prompt.trim().is_empty() {
        return error("name and prompt must not be empty".into());
    }
    if mode != "readonly" && mode != "auto" {
        return error("mode must be readonly or auto (headless tasks never ask)".into());
    }
    let minutes = match scheduler::parse_interval(every) {
        Ok(m) => m,
        Err(e) => return error(e),
    };
    let mut t = json!({"name": name.trim(), "prompt": prompt.trim(), "everyMinutes": minutes, "cwd": cwd, "mode": mode});
    if let Some(v) = timeout_minutes {
        if !v.is_finite() || v <= 0.0 || v > 1440.0 {
            return error("timeoutMinutes must be > 0 and <= 1440".into());
        }
        t["timeoutMinutes"] = json!(v);
    }
    match scheduler::add_task(t) {
        Err(e) => error(e),
        Ok(()) => {
            let timeout = timeout_minutes
                .map(|v| format!(" · timeout {v}m"))
                .unwrap_or_default();
            text(format!("scheduled \"{}\" every {minutes}m ({mode}) in {cwd}{timeout}. It runs while any tango window (or `tango serve`) is open.", name.trim()))
        }
    }
}

pub fn schedule_remove_tool(name: &str) -> Value {
    match scheduler::remove_task(name) {
        Ok(g) => text(format!("removed \"{}\"", g["name"].as_str().unwrap_or(""))),
        Err(e) => error(e),
    }
}

pub fn notify_tool(title: Option<&str>, body: &str) -> Value {
    match scheduler::feishu_webhook() {
        None => error(
            "no feishuWebhook in ~/.tango/config.json — set it or ask the user where to send"
                .into(),
        ),
        Some(hook) => match scheduler::send_feishu(&hook, title.unwrap_or("tango"), body) {
            Ok(()) => text("sent".into()),
            Err(e) => error(format!("notify failed: {e}")),
        },
    }
}
