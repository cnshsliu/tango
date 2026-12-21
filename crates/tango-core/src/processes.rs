//! Background shell processes (bash background: true). Mirrors src/core/processes.ts:
//! own process group, bounded output tail, SIGTERM→3s→SIGKILL stop, at most 8 running.
use crate::env_file::child_env_at;
use crate::shell::{kill_process_tree, shell_invocation};
use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MAX_RUNNING: usize = 8;
const MAX_TAIL: usize = 200_000;
pub const GRACE_MS: u64 = 2000;

pub struct BgProcess {
    pub id: String,
    pub pid: u32,
    pub command: String,
    pub cwd: String,
    pub started_at: u64,
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
    pub done: bool,
    pub output: String,
    pub dropped: usize,
}

static PROCS: Mutex<Option<BTreeMap<String, BgProcess>>> = Mutex::new(None);
static SEQ: Mutex<u64> = Mutex::new(0);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn list_processes() -> Vec<BgProcess> {
    let g = PROCS.lock().unwrap();
    g.as_ref()
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default()
}

pub fn running() -> Vec<BgProcess> {
    list_processes().into_iter().filter(|p| !p.done).collect()
}

pub fn get_process(id: &str) -> Option<BgProcess> {
    let g = PROCS.lock().unwrap();
    g.as_ref().and_then(|m| m.get(id.trim()).cloned())
}

impl Clone for BgProcess {
    fn clone(&self) -> Self {
        BgProcess {
            id: self.id.clone(),
            pid: self.pid,
            command: self.command.clone(),
            cwd: self.cwd.clone(),
            started_at: self.started_at,
            exit_code: self.exit_code,
            signal: self.signal.clone(),
            done: self.done,
            output: self.output.clone(),
            dropped: self.dropped,
        }
    }
}

pub fn start_process(command: &str, cwd: &str) -> Result<String, String> {
    if running().len() >= MAX_RUNNING {
        return Err(format!(
            "already {MAX_RUNNING} background processes running; stop one with process_stop first"
        ));
    }
    let inv = shell_invocation(command, false, false);
    let mut cmd = std::process::Command::new(&inv.file);
    cmd.args(&inv.args)
        .current_dir(cwd)
        .envs(child_env_at(cwd, &Default::default()))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    crate::shell::detach_from_terminal(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let pid = child.id();
    let mut seq = SEQ.lock().unwrap();
    *seq += 1;
    let id = format!("p{seq}");
    drop(seq);
    {
        let mut g = PROCS.lock().unwrap();
        g.get_or_insert_with(BTreeMap::new).insert(
            id.clone(),
            BgProcess {
                id: id.clone(),
                pid,
                command: command.to_string(),
                cwd: cwd.to_string(),
                started_at: now_ms(),
                exit_code: None,
                signal: None,
                done: false,
                output: String::new(),
                dropped: 0,
            },
        );
    }
    let id2 = id.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        #[cfg(unix)]
        let fds: Vec<i32> = {
            use std::os::unix::io::AsRawFd;
            let mut v = Vec::new();
            if let Some(p) = child.stdout.as_ref() {
                v.push(p.as_raw_fd());
            }
            if let Some(p) = child.stderr.as_ref() {
                v.push(p.as_raw_fd());
            }
            v
        };
        let _so = child.stdout.take();
        let _se = child.stderr.take();
        // the Windows reader below owns the pipes it needs; on Unix both stay as-is so
        // as_raw_fd() below can poll them (taking them first would leave None there)
        #[cfg(not(unix))]
        let (so, se) = (_so, _se);
        // interleave by polling both pipes (arrival order, like the TS data events)
        #[cfg(unix)]
        {
            for fd in &fds {
                unsafe {
                    let fl = libc::fcntl(*fd, libc::F_GETFL);
                    libc::fcntl(*fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
                }
            }
            let mut open: Vec<bool> = fds.iter().map(|_| true).collect();
            loop {
                let mut pf: Vec<libc::pollfd> = fds
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| open[*i])
                    .map(|(_, fd)| libc::pollfd {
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
                for p in pf.iter() {
                    if p.revents & (libc::POLLIN | libc::POLLHUP) == 0 {
                        continue;
                    }
                    let n = unsafe {
                        libc::read(p.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len())
                    };
                    if n > 0 {
                        let chunk = String::from_utf8_lossy(&buf[..n as usize]).to_string();
                        let mut g = PROCS.lock().unwrap();
                        if let Some(pr) = g.as_mut().and_then(|m| m.get_mut(&id2)) {
                            pr.output += &chunk;
                            if pr.output.chars().count() > MAX_TAIL {
                                let cut = pr.output.chars().count() - MAX_TAIL;
                                pr.output = pr.output.chars().skip(cut).collect();
                                pr.dropped += cut;
                            }
                        }
                    } else if n == 0
                        || (n < 0
                            && std::io::Error::last_os_error().raw_os_error() != Some(libc::EAGAIN))
                    {
                        if let Some(i) = fds.iter().position(|f| *f == p.fd) {
                            open[i] = false;
                        }
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            use std::io::Read;
            let mut pipes: Vec<Box<dyn Read + Send>> = Vec::new();
            if let Some(p) = so {
                pipes.push(Box::new(p));
            }
            if let Some(p) = se {
                pipes.push(Box::new(p));
            }
            for mut p in pipes {
                loop {
                    match p.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let chunk = String::from_utf8_lossy(&buf[..n]).to_string();
                            let mut g = PROCS.lock().unwrap();
                            if let Some(pr) = g.as_mut().and_then(|m| m.get_mut(&id2)) {
                                pr.output += &chunk;
                            }
                        }
                    }
                }
            }
        }
        let status = child.wait().ok();
        let mut g = PROCS.lock().unwrap();
        if let Some(pr) = g.as_mut().and_then(|m| m.get_mut(&id2)) {
            pr.done = true;
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                if let Some(sig) = status.and_then(|s| s.signal()) {
                    pr.signal = Some(match sig {
                        libc::SIGTERM => "SIGTERM".into(),
                        libc::SIGKILL => "SIGKILL".into(),
                        libc::SIGINT => "SIGINT".into(),
                        other => format!("SIG{other}"),
                    });
                }
            }
            pr.exit_code = status.and_then(|s| s.code());
            // written down for the next prompt in this directory (crate::bgresults)
            crate::bgresults::record(
                &pr.cwd,
                &pr.id,
                pr.pid,
                &pr.command,
                pr.exit_code,
                pr.signal.as_deref(),
                pr.started_at,
                &pr.output,
            );
        }
    });
    Ok(id)
}

pub fn stop_process(id: &str, grace_ms: u64) -> bool {
    let Some(p) = get_process(id) else {
        return false;
    };
    if p.done {
        return true;
    }
    crate::shell::kill_process_tree_sig(p.pid, crate::shell::SIGTERM);
    let start = Instant::now();
    loop {
        if get_process(id).map(|p| p.done).unwrap_or(true) {
            return true;
        }
        if start.elapsed() >= Duration::from_millis(grace_ms) {
            kill_process_tree(p.pid);
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn tail(p: &BgProcess, lines: usize) -> String {
    let all: Vec<&str> = p.output.trim_end().split('\n').collect();
    let n = lines.max(1);
    all[all.len().saturating_sub(n)..].join("\n")
}

pub fn describe(p: &BgProcess) -> String {
    let secs = ((now_ms() - p.started_at) as f64 / 1000.0).round() as i64;
    let state = if !p.done {
        format!("running {secs}s")
    } else if let Some(sig) = &p.signal {
        format!("killed ({sig})")
    } else {
        format!(
            "exited {}",
            p.exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "null".into())
        )
    };
    format!("{} pid {} [{state}] {}", p.id, p.pid, p.command)
}

pub fn reset() {
    for p in running() {
        kill_process_tree(p.pid);
    }
    *PROCS.lock().unwrap() = None;
}

/// How long `stop_all` waits after SIGTERM before it SIGKILLs what is left.
pub const STOP_ALL_GRACE_MS: u64 = 2000;

/// Stop every background process this process started (its whole tree): SIGTERM first,
/// then up to `grace_ms` in total for them to end, then SIGKILL the rest. Called when
/// tango closes, so a `bash` background command never outlives the session that started it.
pub fn stop_all(grace_ms: u64) {
    let procs = running();
    if procs.is_empty() {
        return;
    }
    for p in &procs {
        crate::shell::kill_process_tree_sig(p.pid, crate::shell::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_millis(grace_ms);
    while !running().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    for p in running() {
        kill_process_tree(p.pid);
    }
    *PROCS.lock().unwrap() = None;
}

/// Processes that finished since the last call: the ones the UI should be told about now,
/// without waiting for the next prompt. `seen` remembers what was already announced.
pub fn newly_finished(seen: &mut HashSet<String>, procs: &[BgProcess]) -> Vec<BgProcess> {
    let mut out = Vec::new();
    for p in procs {
        if p.done && seen.insert(p.id.clone()) {
            out.push(p.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(id: &str, done: bool) -> BgProcess {
        BgProcess {
            id: id.into(),
            pid: 1,
            command: "echo hi".into(),
            cwd: "/w".into(),
            started_at: 0,
            exit_code: if done { Some(0) } else { None },
            signal: None,
            done,
            output: String::new(),
            dropped: 0,
        }
    }

    #[test]
    fn newly_finished_reports_each_done_process_once() {
        let mut seen = HashSet::new();
        let procs = vec![proc("p1", true), proc("p2", false)];
        let first = newly_finished(&mut seen, &procs);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].id, "p1");
        // running p2 finishes later; p1 is not re-announced
        let procs = vec![proc("p1", true), proc("p2", true)];
        let second = newly_finished(&mut seen, &procs);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].id, "p2");
        assert!(newly_finished(&mut seen, &procs).is_empty());
    }
}
