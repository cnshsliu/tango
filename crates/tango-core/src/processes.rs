//! Background shell processes (bash background: true). Mirrors src/core/processes.ts:
//! own process group, bounded output tail, SIGTERM→3s→SIGKILL stop, at most 8 running.
use crate::env_file::child_env_at;
use crate::shell::{kill_process_tree, shell_invocation};
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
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
    /// What a completion does on the model channel: `"continue"` (default) or `"notify"`.
    pub on_complete: String,
}

/// The completion policies a background process accepts.
pub const ON_COMPLETE_POLICIES: [&str; 2] = ["notify", "continue"];

/// Refuse anything but the two policies; this is checked before any spawn so a bad value
/// never starts a process.
fn validate_policy(policy: &str) -> Result<(), String> {
    if ON_COMPLETE_POLICIES.contains(&policy) {
        Ok(())
    } else {
        Err("bash: onComplete must be notify or continue".into())
    }
}

static PROCS: Mutex<Option<BTreeMap<String, BgProcess>>> = Mutex::new(None);
static SEQ: Mutex<u64> = Mutex::new(0);

/// A live-transition listener: the fresh row (started) or its final row (finished). It runs
/// AFTER the table has been updated and NEVER under its lock — a listener may call back into
/// this module (`list_processes`, `get_process`) without deadlocking.
pub type BgListener = Arc<dyn Fn(&BgProcess) + Send + Sync>;

static START_LISTENERS: Mutex<Vec<BgListener>> = Mutex::new(Vec::new());
static FINISH_LISTENERS: Mutex<Vec<BgListener>> = Mutex::new(Vec::new());

/// The one global that keeps parallel tests from racing a `reset()` against another test's
/// live run of the process table.
#[cfg(test)]
pub(crate) static TEST_TABLE_LOCK: Mutex<()> = Mutex::new(());

/// Register a listener fired once per process spawn, after the row is in the table.
pub fn on_start(l: BgListener) {
    START_LISTENERS.lock().unwrap_or_else(|p| p.into_inner()).push(l);
}

/// Register a listener fired once per process exit, after the row is final and the exit has
/// been persisted (`bgresults::record`).
pub fn on_finish(l: BgListener) {
    FINISH_LISTENERS.lock().unwrap_or_else(|p| p.into_inner()).push(l);
}

/// Run one listener list against a row. The list is cloned out under its own lock and run
/// unlocked, so a listener that takes any lock of this module cannot deadlock.
fn emit(listeners: &Mutex<Vec<BgListener>>, p: &BgProcess) {
    let ls = listeners.lock().unwrap_or_else(|p| p.into_inner()).clone();
    for l in ls {
        l(p);
    }
}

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
            on_complete: self.on_complete.clone(),
        }
    }
}

/// Start a background command on the default policy (`continue`).
pub fn start_process(command: &str, cwd: &str) -> Result<String, String> {
    start_process_with_policy(command, cwd, "continue")
}

/// Start a background command with an explicit completion policy (`"notify"` or `"continue"`).
/// The policy is validated before the spawn (an invalid one starts nothing) and stored on the
/// row at insertion time, never patched on afterwards: an immediate `exit 0` could finish and
/// be reported before a later patch landed.
pub fn start_process_with_policy(command: &str, cwd: &str, policy: &str) -> Result<String, String> {
    validate_policy(policy)?;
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
    let row = {
        let mut g = PROCS.lock().unwrap();
        let p = BgProcess {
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
            on_complete: policy.to_string(),
        };
        g.get_or_insert_with(BTreeMap::new).insert(id.clone(), p.clone());
        p
    };
    // Started fires after the table holds the row, never under its lock (a listener may read
    // the table). This is the one live start transition: the serve turns it into the real-time
    // `background` started frame.
    emit(&START_LISTENERS, &row);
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
        // The row is finalized and cloned under the lock, then the lock is dropped: the
        // persistence and the listeners both run outside it, listeners last (after the record
        // is on disk), and a listener may call `list_processes` freely.
        let finished = {
            let mut g = PROCS.lock().unwrap();
            let mut done_row = None;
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
                done_row = Some(pr.clone());
            }
            done_row
        };
        if let Some(pr) = finished {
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
                &pr.on_complete,
            );
            // one live finish transition: the serve's ✓/✗ notice poll and the typed
            // `background` finished frame both hang off this
            emit(&FINISH_LISTENERS, &pr);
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
    // Test isolation: a fresh table ships with no listeners, so a previous test's registrations
    // never see (or double-count) another test's transitions.
    START_LISTENERS.lock().unwrap_or_else(|p| p.into_inner()).clear();
    FINISH_LISTENERS.lock().unwrap_or_else(|p| p.into_inner()).clear();
}

/// Test helper: block until `id` has left the running state, polling every 10ms; panic with
/// the process's tail when the timeout passes first.
pub fn wait_for_test(id: &str, timeout: Duration) -> BgProcess {
    let start = Instant::now();
    loop {
        if let Some(p) = get_process(id) {
            if p.done {
                return p;
            }
        } else {
            panic!("wait_for_test: no such process {id}");
        }
        if start.elapsed() >= timeout {
            let tail = get_process(id).map(|p| tail(&p, 20)).unwrap_or_default();
            panic!("process {id} not done after {timeout:?}; tail:\n{tail}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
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
    use std::sync::atomic::{AtomicUsize, Ordering};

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
            on_complete: "continue".into(),
        }
    }

    /// The completion policy is stored on the row at insertion time: it is set with the row,
    /// never patched onto a started process after the fact (an instant `exit 0` could finish
    /// and be reported before a patch landed).
    #[test]
    fn background_bash_defaults_to_continue_but_accepts_notify() {
        let _table = table_lock();
        let _guard = crate::ENV_MUTEX.lock().unwrap_or_else(|p| p.into_inner());
        let prev = std::env::var_os("TANGO_HOME");
        let home = isolated_home("on-complete");
        std::env::set_var("TANGO_HOME", &home);

        reset();
        let id = start_process("exit 0", ".").expect("spawn exit 0");
        assert_eq!(
            get_process(&id).expect("row").on_complete,
            "continue",
            "start_process is the continue policy"
        );
        let id2 = start_process_with_policy("exit 0", ".", "notify").expect("spawn notify exit 0");
        assert_eq!(get_process(&id2).expect("row").on_complete, "notify");
        wait_for_test(&id, Duration::from_secs(10));
        wait_for_test(&id2, Duration::from_secs(10));
        assert_eq!(
            get_process(&id2).expect("row").on_complete,
            "notify",
            "the policy survives the exit path"
        );

        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        reset();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn an_invalid_on_complete_policy_is_refused_before_spawning() {
        let _table = table_lock();
        reset();
        let err = start_process_with_policy("exit 0", ".", "loud").expect_err("invalid policy");
        assert_eq!(err, "bash: onComplete must be notify or continue");
        assert!(
            list_processes().is_empty(),
            "no process was started for an invalid policy"
        );
        // an empty policy is not "unset": the caller passes "continue" for the default
        let err = start_process_with_policy("exit 0", ".", "").expect_err("empty policy");
        assert_eq!(err, "bash: onComplete must be notify or continue");
        assert!(list_processes().is_empty());
        reset();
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

    /// The live process table is one global: tests that drive it for real take this lock, so
    /// two tests never race a reset against another's run.
    pub(crate) fn table_lock() -> std::sync::MutexGuard<'static, ()> {
        TEST_TABLE_LOCK.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// An isolated TANGO_HOME for a test that really spawns processes: the exit path persists
    /// to `bgresults`, and that must never be the developer's own home.
    fn isolated_home(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "tango-procs-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn finish_listeners_can_read_the_process_table_without_deadlocking() {
        let _table = table_lock();
        let _guard = crate::ENV_MUTEX.lock().unwrap_or_else(|p| p.into_inner());
        let prev = std::env::var_os("TANGO_HOME");
        let home = isolated_home("finish-listener");
        std::env::set_var("TANGO_HOME", &home);

        reset();
        let (finished, notifications) = std::sync::mpsc::channel();
        on_finish(Arc::new(move |p: &BgProcess| {
            // This would deadlock if the listener ran under the table lock.
            let visible = list_processes().iter().any(|q| q.id == p.id && q.done);
            finished.send((p.id.clone(), visible)).unwrap();
        }));
        let id = start_process("exit 0", ".").expect("spawn exit 0");
        // The row becomes done *before* bgresults persistence and notification.
        // Wait for the callback itself, not just the earlier table transition.
        let event = notifications
            .recv_timeout(Duration::from_secs(10))
            .expect("finish listener did not return");
        assert_eq!(event, (id, true), "listener must see its finished row");
        assert!(
            notifications.try_recv().is_err(),
            "duplicate finish notification"
        );

        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        reset();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn start_listeners_see_exactly_one_started_per_process_and_reset_clears_them() {
        let _table = table_lock();
        let _guard = crate::ENV_MUTEX.lock().unwrap_or_else(|p| p.into_inner());
        let prev = std::env::var_os("TANGO_HOME");
        let home = isolated_home("start-listener");
        std::env::set_var("TANGO_HOME", &home);

        reset();
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = hits.clone();
        on_start(Arc::new(move |p: &BgProcess| {
            assert!(!p.done, "started is a live row, not a finish");
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        let id = start_process("exit 0", ".").expect("spawn exit 0");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "started fired before start_process returned"
        );
        wait_for_test(&id, Duration::from_secs(10));

        // reset clears the listener lists with the table: a later test sees none of these
        reset();
        let id2 = start_process("exit 0", ".").expect("spawn exit 0 after reset");
        wait_for_test(&id2, Duration::from_secs(10));
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "reset dropped the listener: no second emission"
        );

        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        reset();
        let _ = std::fs::remove_dir_all(&home);
    }
}
