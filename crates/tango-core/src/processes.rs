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
    /// The resource class (`job` default, `service`, `watcher`, `persistent`) this background
    /// process was started as. The model sees the class, never the idle reclamation rule that
    /// comes with it (see [`resource_kind`]).
    pub resource_kind: String,
    /// Process ids this resource depends on; a temporary (`service` / `watcher`) is only
    /// reclaimed once every dependency has exited (see [`reap_idle_resources`]).
    pub depends_on: Vec<String>,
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

/// The resource classes a background process can be started as (the model sees them as
/// `resourceKind` on the `bash` tool). The default `job` is what an ordinary
/// `background: true` call gets; the other three say how long the row is meant to live:
/// - `job`: ordinary background work; nothing reclaims it (it ends with the serve or
///   `process_stop`), and it can be depended on like any other resource.
/// - `service`: a long-running server (a dev server, an API); temporary — once everything it
///   depends on has exited it is reclaimed after an idle window.
/// - `watcher`: a file watcher or poll loop; same temporary treatment as `service`.
/// - `persistent`: a process that must survive (a database, a queue); never reclaimed
///   automatically, exactly like today's `background: true`.
pub const RESOURCE_KINDS: [&str; 4] = ["job", "service", "watcher", "persistent"];

/// The classes that are temporary: reclaimed automatically once their dependencies (if any)
/// have exited and the idle window has passed. `job` and `persistent` are never reclaimed.
pub fn is_temporary(kind: &str) -> bool {
    kind == "service" || kind == "watcher"
}

/// Refuse anything but the four classes; checked before any spawn so a bad value never starts
/// a process. An absent (null/missing) `resourceKind` is the default `job`; a wrong string or
/// a non-string is refused.
fn validate_resource_kind(kind: &str) -> Result<(), String> {
    if RESOURCE_KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(
            "bash: resourceKind must be one of job, service, watcher, persistent".into(),
        )
    }
}

/// Refuse a `dependsOn` entry that is empty. The shape (a string array, no self-reference —
/// the id is only known after the spawn, so the caller cannot pass one) is the caller's
/// contract; this catches the degenerate value.
fn validate_depends_on(deps: &[String]) -> Result<(), String> {
    for d in deps {
        if d.is_empty() {
            return Err("bash: dependsOn must not contain empty strings".into());
        }
    }
    Ok(())
}

/// How long a temporary resource (`service` / `watcher`) waits after its last dependency has
/// exited before it is reclaimed: 5 minutes, long enough that a short gap between a dev
/// server and its watcher does not tear down either.
pub const TEMPORARY_IDLE_GRACE_MS: u64 = 5 * 60 * 1000;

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
            resource_kind: self.resource_kind.clone(),
            depends_on: self.depends_on.clone(),
        }
    }
}

/// Start a background command with an explicit resource class, completion policy and dependency
/// list. The class and policy are validated before the spawn (an invalid one starts nothing);
/// the dependencies are validated the same way (they must be strings, non-empty, and none of
/// them may be the new process itself — which cannot happen at spawn time because the id is
/// only known after, so this check is deferred to [`start_process_with_resource`]'s caller
/// contract: it never passes its own id). The values are stored on the row at insertion time,
/// never patched on afterwards.
pub fn start_process_with_resource(
    command: &str,
    cwd: &str,
    kind: &str,
    policy: &str,
    deps: &[String],
) -> Result<String, String> {
    start_process_with_resource_env(command, cwd, kind, policy, deps, &BTreeMap::new())
}

/// [`start_process_with_resource`] with per-agent extra environment layered over the env files.
/// Used by the bash tool so a scheduled task's background subprocesses carry the same identity
/// as its foreground ones without touching this process's environment.
pub fn start_process_with_resource_env(
    command: &str,
    cwd: &str,
    kind: &str,
    policy: &str,
    deps: &[String],
    extra_env: &BTreeMap<String, String>,
) -> Result<String, String> {
    validate_policy(policy)?;
    validate_resource_kind(kind)?;
    validate_depends_on(deps)?;
    if running().len() >= MAX_RUNNING {
        return Err(format!(
            "already {MAX_RUNNING} background processes running; stop one with process_stop first"
        ));
    }
    // A successful log consumer (e.g. `cargo test | tail`) must not hide a failed job.
    #[cfg(unix)]
    let inv = shell_invocation(&format!("set -o pipefail\n{command}"), false, false);
    #[cfg(not(unix))]
    let inv = shell_invocation(command, false, false);
    let mut cmd = std::process::Command::new(&inv.file);
    cmd.args(&inv.args)
        .current_dir(cwd)
        .envs(child_env_at(cwd, extra_env))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    crate::shell::detach_from_terminal(&mut cmd);
    let child = cmd.spawn().map_err(|e| e.to_string())?;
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
            resource_kind: kind.to_string(),
            depends_on: deps.to_vec(),
        };
        g.get_or_insert_with(BTreeMap::new).insert(id.clone(), p.clone());
        // Register ownership while still holding PROCS (fixed lock order PROCS -> OWNERS), and
        // refresh every temporary's idle state: a new consumer pointing at an existing
        // service/watcher must immediately clear its idle clock (reverse keep-alive).
        {
            let mut owners = OWNERS.lock().unwrap_or_else(|p| p.into_inner());
            let map = owners.get_or_insert_with(BTreeMap::new);
            map.insert(
                id.clone(),
                ResourceOwner {
                    id: id.clone(),
                    pid,
                    kind: kind.to_string(),
                    depends_on: deps.to_vec(),
                    idle_since: None,
                },
            );
            update_idle_state(g.as_ref(), map, p.started_at);
        }
        p
    };
    // Started fires after the table holds the row, never under its lock (a listener may read
    // the table). This is the one live start transition: the serve turns it into the real-time
    // `background` started frame.
    emit(&START_LISTENERS, &row);
    spawn_reader_and_wait(child, &id);
    Ok(id)
}

/// Start a background command on the default policy (`continue`) and default resource class
/// (`job`), with no dependencies.
pub fn start_process(command: &str, cwd: &str) -> Result<String, String> {
    start_process_with_resource(command, cwd, "job", "continue", &[])
}

/// Start a background command with an explicit completion policy (`"notify"` or `"continue"`),
/// default resource class (`job`), no dependencies.
pub fn start_process_with_policy(command: &str, cwd: &str, policy: &str) -> Result<String, String> {
    start_process_with_resource(command, cwd, "job", policy, &[])
}

/// The reader + wait half of a spawn, split out so every start path shares it. Returns nothing:
/// the caller already has the id (it allocated it, inserted the row and fired `started`).
fn spawn_reader_and_wait(mut child: std::process::Child, id: &str) {
    let id2 = id.to_string();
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
            // Publish `done` and the idle clocks together, under the fixed PROCS -> OWNERS
            // order: whichever resource just exited (a forward dependency of a temporary, or
            // the last consumer keeping a service/watcher alive) releases its holders only
            // when every live dependency/dependent is gone.
            if done_row.is_some() {
                let now = now_ms();
                let mut owners = OWNERS.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(owners) = owners.as_mut() {
                    update_idle_state(g.as_ref(), owners, now);
                }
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
    // A reset is a fresh start (a test, or a serve restart): nothing owned may survive it.
    clear_state();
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
    // The shutdown policy is unchanged (kill everything this serve started); the ownership
    // records go with the table — nothing owned survives the serve.
    clear_state();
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

// ---------- resource classes: reclamation of temporary background resources ----------
//
// The model can start a background resource as a `job` (ordinary work), a `service` or a
// `watcher` (temporary: a dev server, a file watcher) or a `persistent` resource (a database,
// a queue). Temporary resources are reclaimed automatically — but only ones **this serve
// started**: the ownership record below is the single source of truth, and no pid or
// command-string matching is ever consulted, so a recycled pid or a look-alike command can
// never be reaped. A resource with a dependency still running is never reclaimed, however
// long it has been idle; `job` and `persistent` are never reclaimed at all.

/// Ownership of one background resource, keyed by the display id (`p1`, `p2`, …) the table
/// handed out.
#[derive(Clone, Debug)]
pub struct ResourceOwner {
    /// The process id this serve spawned (`pN`).
    pub id: String,
    /// The pid the spawn returned — recorded, never used to find or identify a process.
    pub pid: u32,
    /// The `resourceKind` the resource was started as (`job`, `service`, `watcher`,
    /// `persistent`).
    pub kind: String,
    /// Process ids this resource depends on.
    pub depends_on: Vec<String>,
    /// When the last dependency of a temporary resource exited (ms epoch): the idle clock
    /// starts there. `None` until every dependency has exited.
    pub idle_since: Option<u64>,
}

/// This serve's owned resources. Seeded on the first [`register_resource`], kept in step by
/// [`release_temporary_resources`] and [`reset`]; ids are only ever added here by a spawn this
/// process made.
static OWNERS: Mutex<Option<BTreeMap<String, ResourceOwner>>> = Mutex::new(None);

/// Record that this serve spawned `id` as a resource of class `kind` depending on `deps`.
/// Called by every start path right after the row lands in the table; the ownership is the
/// only basis on which a resource may ever be reclaimed.
pub fn register_resource(id: &str, pid: u32, kind: &str, deps: &[String]) {
    let mut g = OWNERS.lock().unwrap_or_else(|p| p.into_inner());
    g.get_or_insert_with(BTreeMap::new).insert(
        id.trim().to_string(),
        ResourceOwner {
            id: id.trim().to_string(),
            pid,
            kind: kind.to_string(),
            depends_on: deps.to_vec(),
            idle_since: None,
        },
    );
}

/// The resource class of `id` as this serve started it: `"job"` for anything this serve did
/// not register (an unknown id, or a row predating the ownership record).
pub fn resource_kind(id: &str) -> String {
    let g = OWNERS.lock().unwrap_or_else(|p| p.into_inner());
    g.as_ref()
        .and_then(|m| m.get(id.trim()))
        .map(|o| o.kind.clone())
        .unwrap_or_else(|| "job".into())
}

/// Every resource this serve owns, in id order.
pub fn owned_resources() -> Vec<ResourceOwner> {
    let g = OWNERS.lock().unwrap_or_else(|p| p.into_inner());
    g.as_ref()
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default()
}

/// Forget the ownership of `id` (a resource this serve stopped or reaped, or a table reset):
/// it is no longer a candidate for anything automatic.
pub fn unregister_resource(id: &str) {
    let mut g = OWNERS.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(m) = g.as_mut() {
        m.remove(id.trim());
    }
}

/// Is `id` a resource this serve owns? (The guard every automatic path checks before it acts.)
pub fn is_owned_resource(id: &str) -> bool {
    let g = OWNERS.lock().unwrap_or_else(|p| p.into_inner());
    g.as_ref().is_some_and(|m| m.contains_key(id.trim()))
}

/// Is any live process holding `id`? A temporary resource is held by (a) a dependency in its
/// own `depends_on` that is still running, and (b) any live process whose `depends_on` names
/// it (reverse keep-alive: a `job` pointing at a running `service`/`watcher` keeps it alive).
/// Unknown/exited ids hold nothing.
fn resource_held(
    table: Option<&BTreeMap<String, BgProcess>>,
    id: &str,
    depends_on: &[String],
) -> bool {
    let Some(table) = table else { return false };
    let forward = depends_on
        .iter()
        .any(|d| table.get(d.trim()).is_some_and(|p| !p.done));
    if forward {
        return true;
    }
    table.values().any(|p| {
        p.id != id && !p.done && p.depends_on.iter().any(|d| d.trim() == id)
    })
}

/// Recompute every temporary owner's idle clock against the current table. Called with BOTH
/// tables already locked in the fixed PROCS -> OWNERS order.
fn update_idle_state(
    table: Option<&BTreeMap<String, BgProcess>>,
    owners: &mut BTreeMap<String, ResourceOwner>,
    now: u64,
) {
    for o in owners.values_mut().filter(|o| is_temporary(&o.kind)) {
        if resource_held(table, &o.id, &o.depends_on) {
            o.idle_since = None;
        } else {
            o.idle_since.get_or_insert(now);
        }
    }
}

/// The temporary resources (`service` / `watcher`) this serve owns whose idle window has
/// passed: every dependency and every consumer has exited and [`TEMPORARY_IDLE_GRACE_MS`] has
/// elapsed since the last one did. `job` and `persistent` are never listed; a resource held
/// by a live dependency or dependent is never listed, however long it has been idle.
pub fn idle_resources(now_ms: u64) -> Vec<String> {
    let rows = PROCS.lock().unwrap();
    let mut owners = OWNERS.lock().unwrap_or_else(|p| p.into_inner());
    let Some(owners) = owners.as_mut() else {
        return Vec::new();
    };
    update_idle_state(rows.as_ref(), owners, now_ms);
    owners
        .values()
        .filter(|o| {
            is_temporary(&o.kind)
                && o.idle_since
                    .is_some_and(|s| now_ms.saturating_sub(s) >= TEMPORARY_IDLE_GRACE_MS)
        })
        .map(|o| o.id.clone())
        .collect()
}

/// Reclaim the idle temporary resources ([`idle_resources`]): each one is stopped through the
/// existing `stop_process` path (SIGTERM → grace → SIGKILL, the same shutdown policy every
/// other stop uses) and its ownership is dropped. Returns the ids actually reclaimed, in id
/// order. A resource whose process this serve owns but whose row vanished from the table is
/// still released (its ownership is stale), without a kill.
pub fn reap_idle_resources(now_ms: u64) -> Vec<String> {
    let ids = idle_resources(now_ms);
    let mut reclaimed = Vec::new();
    for id in &ids {
        // only ever stop what this serve started, through the row the table itself holds:
        // no pid is looked up, no command is matched — the ownership record is the identity
        if get_process(id).is_some() {
            stop_process(id, GRACE_MS);
        }
        unregister_resource(id);
        reclaimed.push(id.clone());
    }
    reclaimed
}

/// Release every temporary resource this serve owns, whatever its idle state: stop the ones
/// still running (through `stop_process`, the existing shutdown policy) and drop their
/// ownership. Called at serve shutdown next to [`stop_all`] — by then the table may already be
/// gone, so the ownership map is what is left to clean. Returns the released ids.
pub fn release_temporary_resources() -> Vec<String> {
    let ids: Vec<String> = {
        let g = OWNERS.lock().unwrap_or_else(|p| p.into_inner());
        g.as_ref()
            .map(|m| {
                m.values()
                    .filter(|o| is_temporary(&o.kind))
                    .map(|o| o.id.clone())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut released = Vec::new();
    for id in ids {
        if get_process(&id).is_some() {
            stop_process(&id, GRACE_MS);
        }
        unregister_resource(&id);
        released.push(id);
    }
    released
}

/// Parse the stable uid `process:<pid>:<startedAt>` (the persisted process identity). Any
/// other shape — `process-result:…`, extra colons, non-numeric fields — is rejected.
fn parse_process_uid(uid: &str) -> Option<(u32, u64)> {
    let rest = uid.strip_prefix("process:")?;
    let (pid, started) = rest.split_once(':')?;
    if pid.is_empty()
        || started.is_empty()
        || started.contains(':')
        || !pid.chars().all(|c| c.is_ascii_digit())
        || !started.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some((pid.parse().ok()?, started.parse().ok()?))
}

/// Release the temporary resources named by `uids` (stable `process:<pid>:<startedAt>` ids)
/// that this serve owns and that are still running. Only `service` / `watcher` resources
/// owned by this instance are eligible; `job`, `persistent`, external/unknown processes and
/// malformed uids are left untouched. A resource that still has a live dependency or live
/// dependent is deferred (left for the normal idle path). Returns the display ids (`pN`)
/// actually released. Takes PROCS before OWNERS, like every other two-table path.
pub fn release_goal_resources(uids: &[String]) -> Vec<String> {
    let wanted: HashSet<(u32, u64)> = uids
        .iter()
        .filter_map(|u| parse_process_uid(u))
        .collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let ids: Vec<String> = {
        let rows = PROCS.lock().unwrap();
        let owners = OWNERS.lock().unwrap_or_else(|p| p.into_inner());
        let (Some(table), Some(owners)) = (rows.as_ref(), owners.as_ref()) else {
            return Vec::new();
        };
        table
            .values()
            .filter(|row| {
                if row.done || !wanted.contains(&(row.pid, row.started_at)) {
                    return false;
                }
                let Some(owner) = owners.get(&row.id) else {
                    return false;
                };
                if owner.pid != row.pid {
                    return false;
                }
                if !is_temporary(&owner.kind) || !is_temporary(&row.resource_kind) {
                    return false;
                }
                !resource_held(Some(table), &row.id, &owner.depends_on)
            })
            .map(|row| row.id.clone())
            .collect()
    };
    let mut released = Vec::new();
    for id in ids {
        if get_process(&id).is_some() {
            stop_process(&id, GRACE_MS);
        }
        unregister_resource(&id);
        released.push(id);
    }
    released
}

/// Drop every ownership record: a table [`reset`] means the serve (or a test) started over,
/// and nothing owned may survive it.
fn clear_state() {
    let mut procs = PROCS.lock().unwrap();
    let mut owners = OWNERS.lock().unwrap_or_else(|p| p.into_inner());
    *procs = None;
    *owners = None;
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
            resource_kind: "job".into(),
            depends_on: Vec::new(),
        }
    }

    /// The completion policy is stored on the row at insertion time: it is set with the row,
    /// never patched onto a started process after the fact (an instant `exit 0` could finish
    /// and be reported before a patch landed).
    #[test]
    fn background_bash_defaults_to_continue_but_accepts_notify() {
        let _table = table_lock();
        let _guard = crate::env_guard();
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

    fn process_uid_of(id: &str) -> String {
        let row = get_process(id).expect("row for uid");
        crate::background::process_uid(row.pid, row.started_at)
    }

    #[test]
    fn finish_listeners_can_read_the_process_table_without_deadlocking() {
        let _table = table_lock();
        let _guard = crate::env_guard();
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
        let _guard = crate::env_guard();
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

    // ---------- resource classes: classification, dependency retention, idle reclamation ----------

    /// A spawn that really happened is registered as owned, with the class and dependencies it
    /// was started as; the ownership is what every automatic path keys on.
    #[test]
    #[cfg(unix)]
    fn a_failed_background_pipeline_keeps_the_producer_exit_status() {
        let _table = table_lock();
        let _guard = crate::env_guard();
        reset();
        let id = start_process("(exit 101) 2>&1 | tail -40", ".").unwrap();
        let row = wait_for_test(&id, Duration::from_secs(10));
        assert_eq!(row.exit_code, Some(101));
    }

    #[test]
    fn a_real_spawn_is_registered_as_an_owned_resource_with_its_class_and_deps() {
        let _table = table_lock();
        let _guard = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        let home = isolated_home("resource-owned");
        std::env::set_var("TANGO_HOME", &home);

        reset();
        let id = start_process_with_resource(
            "sleep 5",
            ".",
            "service",
            "continue",
            &["p1".into()],
        )
        .expect("spawn service");
        let row = get_process(&id).expect("row");
        assert_eq!(row.resource_kind, "service");
        assert_eq!(row.depends_on, vec!["p1".to_string()]);
        assert!(is_owned_resource(&id), "the spawn registered ownership");
        assert_eq!(resource_kind(&id), "service");
        assert_eq!(resource_kind("nope"), "job", "an unknown id defaults to job");
        let owned = owned_resources();
        assert!(owned.iter().any(|o| o.id == id && o.kind == "service"));
        assert!(owned.iter().all(|o| o.id != id || o.pid == row.pid));

        // the plain start paths keep the default class and no dependencies
        let j = start_process("exit 0", ".").expect("spawn job");
        assert_eq!(resource_kind(&j), "job");
        wait_for_test(&j, Duration::from_secs(10));

        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        reset();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// An invalid class or a degenerate dependency list is refused before anything spawns.
    #[test]
    fn an_invalid_resource_kind_or_depends_on_is_refused_before_spawning() {
        let _table = table_lock();
        reset();
        let err = start_process_with_resource("exit 0", ".", "daemon", "continue", &[])
            .expect_err("invalid kind");
        assert_eq!(
            err,
            "bash: resourceKind must be one of job, service, watcher, persistent"
        );
        assert!(list_processes().is_empty(), "nothing spawned for a bad kind");
        let err = start_process_with_resource(
            "exit 0",
            ".",
            "service",
            "continue",
            &[String::new()],
        )
        .expect_err("empty dependency");
        assert_eq!(err, "bash: dependsOn must not contain empty strings");
        assert!(list_processes().is_empty());
        reset();
    }

    /// A temporary resource is reclaimed only after its last dependency has exited and the
    /// whole idle window has passed; a dependency still running holds it, however long it has
    /// been idle, and `job` / `persistent` are never reclaimed.
    #[test]
    fn a_temporary_resource_survives_until_its_dependencies_exit_and_the_grace_passes() {
        let _table = table_lock();
        let _guard = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        let home = isolated_home("resource-reap");
        std::env::set_var("TANGO_HOME", &home);
        reset();

        // p1: the dependency (a job that exits immediately); p2: the temporary service that
        // depends on it; p3: a persistent resource; p4: a plain job.
        let dep = start_process_with_resource("exit 0", ".", "job", "continue", &[])
            .expect("spawn dep");
        let svc = start_process_with_resource(
            "sleep 30",
            ".",
            "service",
            "continue",
            &[dep.clone()],
        )
        .expect("spawn service");
        let persistent =
            start_process_with_resource("sleep 30", ".", "persistent", "continue", &[])
                .expect("spawn persistent");
        let job = start_process("sleep 30", ".").expect("spawn job");

        // The dependency has exited (or exits within a moment); the idle clock starts there.
        wait_for_test(&dep, Duration::from_secs(10));
        let t0 = now_ms();
        // one minute in: the window has not passed yet — nothing is reclaimed.
        assert!(
            idle_resources(t0 + 60_000).is_empty(),
            "the grace window has not passed"
        );
        assert!(reap_idle_resources(t0 + 60_000).is_empty());
        assert!(get_process(&svc).is_some(), "the service is still running");
        // five minutes in: the window has passed — the service is reclaimed through the
        // existing stop path, and its ownership is gone.
        let reclaimed = reap_idle_resources(t0 + TEMPORARY_IDLE_GRACE_MS);
        assert_eq!(reclaimed, vec![svc.clone()]);
        assert!(
            get_process(&svc).map(|p| p.done).unwrap_or(false),
            "the service was stopped"
        );
        assert!(!is_owned_resource(&svc), "the reaped resource is no longer owned");
        // the persistent resource and the job are untouched, even past the window.
        assert!(get_process(&persistent).is_some());
        assert!(get_process(&job).is_some());
        assert!(reap_idle_resources(t0 + TEMPORARY_IDLE_GRACE_MS * 2).is_empty());

        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        reset();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A temporary resource with a dependency that is still running is never reclaimed, and a
    /// dependency id this serve never owned holds it just the same (the ownership record, not a
    /// name match, is the identity).
    #[test]
    fn a_dependency_still_running_or_unknown_holds_the_temporary_resource() {
        let _table = table_lock();
        let _guard = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        let home = isolated_home("resource-held");
        std::env::set_var("TANGO_HOME", &home);
        reset();

        let live = start_process("sleep 30", ".").expect("spawn live dep");
        let svc = start_process_with_resource(
            "sleep 30",
            ".",
            "service",
            "continue",
            &[live.clone(), "ghost".into()],
        )
        .expect("spawn service");
        let t0 = now_ms();
        // the live dependency keeps it; the ghost id (never owned) is satisfied on its own,
        // but the live one still holds the resource past any window.
        assert!(idle_resources(t0 + TEMPORARY_IDLE_GRACE_MS * 2).is_empty());
        assert!(reap_idle_resources(t0 + TEMPORARY_IDLE_GRACE_MS * 2).is_empty());
        assert!(get_process(&svc).is_some());

        // once the live dependency exits, the ghost alone cannot hold it: the resource is
        // reclaimed past the window.
        stop_process(&live, GRACE_MS);
        wait_for_test(&live, Duration::from_secs(10));
        let reclaimed = reap_idle_resources(now_ms() + TEMPORARY_IDLE_GRACE_MS);
        assert_eq!(reclaimed, vec![svc.clone()]);

        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        reset();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The reclamation never acts on anything this serve did not start: an ownership record
    /// whose row is gone is released without a kill, and a table reset drops every ownership.
    #[test]
    fn reclamation_never_touches_a_process_this_serve_did_not_start() {
        let _table = table_lock();
        let _guard = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        let home = isolated_home("resource-external");
        std::env::set_var("TANGO_HOME", &home);
        reset();

        // An ownership record for a row that is not in the table (stale, or a hand-registered
        // id): releasing it must not kill anything — there is nothing to kill.
        register_resource("p9", 4242, "service", &[]);
        assert!(is_owned_resource("p9"));
        let released = release_temporary_resources();
        assert_eq!(released, vec!["p9".to_string()]);
        assert!(!is_owned_resource("p9"));

        // A reset drops every ownership: a fresh serve owns nothing.
        let id = start_process_with_resource("sleep 30", ".", "service", "continue", &[])
            .expect("spawn service");
        assert!(is_owned_resource(&id));
        reset();
        assert!(!is_owned_resource(&id), "reset dropped the ownership");
        assert!(owned_resources().is_empty());

        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        reset();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// `release_temporary_resources` stops every owned temporary resource, whatever its idle
    /// state, and leaves `job` / `persistent` rows alone (they die with `stop_all` only).
    #[test]
    fn release_temporary_resources_stops_owned_temporary_resources_immediately() {
        let _table = table_lock();
        let _guard = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        let home = isolated_home("resource-release");
        std::env::set_var("TANGO_HOME", &home);
        reset();

        let svc = start_process_with_resource("sleep 30", ".", "service", "continue", &[])
            .expect("spawn service");
        let watcher = start_process_with_resource("sleep 30", ".", "watcher", "continue", &[])
            .expect("spawn watcher");
        let persistent =
            start_process_with_resource("sleep 30", ".", "persistent", "continue", &[])
                .expect("spawn persistent");
        let job = start_process("sleep 30", ".").expect("spawn job");

        let released = release_temporary_resources();
        assert_eq!(released, vec![svc.clone(), watcher.clone()]);
        assert!(get_process(&svc).map(|p| p.done).unwrap_or(false));
        assert!(get_process(&watcher).map(|p| p.done).unwrap_or(false));
        assert!(get_process(&persistent).is_some(), "persistent survives");
        assert!(get_process(&job).is_some(), "job survives");
        assert!(!is_owned_resource(&svc) && !is_owned_resource(&watcher));

        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        reset();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Reverse keep-alive: a `job` whose `dependsOn` names a running `service`/`watcher`
    /// holds that temporary resource alive. The idle clock starts only after the LAST user
    /// exits, not when the first one does and not since the service started.
    #[test]
    fn a_job_depending_on_a_service_keeps_it_alive_until_the_last_user_exits() {
        let _table = table_lock();
        let _guard = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        let home = isolated_home("reverse-keepalive");
        std::env::set_var("TANGO_HOME", &home);
        reset();

        let svc = start_process_with_resource("sleep 30", ".", "service", "continue", &[])
            .expect("spawn service");
        let watcher = start_process_with_resource("sleep 30", ".", "watcher", "continue", &[])
            .expect("spawn watcher");
        let job1 = start_process_with_resource(
            "sleep 30",
            ".",
            "job",
            "continue",
            &[svc.clone(), watcher.clone()],
        )
        .expect("spawn first user");
        let job2 = start_process_with_resource(
            "sleep 30",
            ".",
            "job",
            "continue",
            &[svc.clone()],
        )
        .expect("spawn second user");

        // While either user lives, both temporaries are held past any idle window.
        let far = now_ms() + TEMPORARY_IDLE_GRACE_MS * 3;
        assert!(idle_resources(far).is_empty());
        assert!(reap_idle_resources(far).is_empty());
        assert!(get_process(&svc).is_some_and(|p| !p.done));
        assert!(get_process(&watcher).is_some_and(|p| !p.done));

        // One user exits: the watcher (used only by job1) starts its clock, the service is
        // still held by job2.
        stop_process(&job1, GRACE_MS);
        wait_for_test(&job1, Duration::from_secs(10));
        let t1 = now_ms();
        // The watcher's grace has not passed yet at +1 minute, and the service is still held.
        assert!(idle_resources(t1 + 60_000).is_empty());
        assert!(get_process(&svc).is_some_and(|p| !p.done));
        // Past the watcher's window it is reclaimed, while job2 keeps the service alive.
        let reclaimed = reap_idle_resources(t1 + TEMPORARY_IDLE_GRACE_MS);
        assert_eq!(reclaimed, vec![watcher.clone()]);
        assert!(get_process(&watcher).is_some_and(|p| p.done));
        assert!(get_process(&svc).is_some_and(|p| !p.done));
        assert!(reap_idle_resources(t1 + TEMPORARY_IDLE_GRACE_MS * 2).is_empty());

        // The last user exits: only now does the service's idle timer start.
        stop_process(&job2, GRACE_MS);
        wait_for_test(&job2, Duration::from_secs(10));
        let t2 = now_ms();
        assert!(idle_resources(t2 + 60_000).is_empty());
        assert!(reap_idle_resources(t2 + 60_000).is_empty());
        assert!(get_process(&svc).is_some_and(|p| !p.done));
        let reclaimed = reap_idle_resources(t2 + TEMPORARY_IDLE_GRACE_MS);
        assert_eq!(reclaimed, vec![svc.clone()]);
        assert!(get_process(&svc).is_some_and(|p| p.done));

        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        reset();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Goal release acts only on the passed stable uids, only for live temporary resources
    /// owned by this instance, defers ones with a live dependency or dependent, and never
    /// touches persistent, job, external, malformed or done uids.
    #[test]
    fn release_goal_resources_only_stops_owned_live_temporary_resources_and_defers_dependents() {
        let _table = table_lock();
        let _guard = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        let home = isolated_home("goal-release");
        std::env::set_var("TANGO_HOME", &home);
        reset();

        // An external process this module never spawned, with a matching uid shape.
        let mut external = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn external");
        let external_uid = crate::background::process_uid(external.id(), now_ms());

        let free_svc = start_process_with_resource("sleep 30", ".", "service", "continue", &[])
            .expect("spawn free service");
        let used_svc = start_process_with_resource("sleep 30", ".", "service", "continue", &[])
            .expect("spawn used service");
        let watcher = start_process_with_resource("sleep 30", ".", "watcher", "continue", &[])
            .expect("spawn watcher");
        let user = start_process_with_resource(
            "sleep 30",
            ".",
            "job",
            "continue",
            &[used_svc.clone()],
        )
        .expect("spawn user job");
        let persistent =
            start_process_with_resource("sleep 30", ".", "persistent", "continue", &[])
                .expect("spawn persistent");
        let job = start_process("sleep 30", ".").expect("spawn job");
        let gated = start_process_with_resource(
            "sleep 30",
            ".",
            "service",
            "continue",
            &[job.clone()],
        )
        .expect("spawn service with live forward dependency");

        let free_uid = process_uid_of(&free_svc);
        let used_uid = process_uid_of(&used_svc);
        let watcher_uid = process_uid_of(&watcher);
        let persistent_uid = process_uid_of(&persistent);
        let job_uid = process_uid_of(&job);
        let gated_uid = process_uid_of(&gated);

        let released = release_goal_resources(&[
            free_uid.clone(),
            used_uid.clone(),
            watcher_uid,
            persistent_uid,
            job_uid,
            gated_uid.clone(),
            external_uid,
            "process:not-a-uid".into(),
            format!("process-result:{free_svc}"),
            String::new(),
        ]);
        assert_eq!(released, vec![free_svc.clone(), watcher.clone()]);
        assert!(get_process(&free_svc).is_some_and(|p| p.done));
        assert!(get_process(&watcher).is_some_and(|p| p.done));
        assert!(!is_owned_resource(&free_svc) && !is_owned_resource(&watcher));
        // Deferred: the service with a live user and the one with a live dependency.
        assert!(get_process(&used_svc).is_some_and(|p| !p.done && is_owned_resource(&used_svc)));
        assert!(get_process(&gated).is_some_and(|p| !p.done && is_owned_resource(&gated)));
        // Never touched: persistent, plain job, external process.
        assert!(get_process(&persistent).is_some_and(|p| !p.done));
        assert!(get_process(&job).is_some_and(|p| !p.done));
        assert!(
            external.try_wait().expect("poll external").is_none(),
            "external process must survive"
        );
        // A done or malformed uid releases nothing (already-released ones are simply gone).
        assert!(release_goal_resources(&["p1".into(), "process:0:0".into()]).is_empty());

        // Once the user exits, the formerly deferred service can be released by uid.
        stop_process(&user, GRACE_MS);
        wait_for_test(&user, Duration::from_secs(10));
        assert_eq!(release_goal_resources(&[used_uid]), vec![used_svc.clone()]);
        assert!(get_process(&used_svc).is_some_and(|p| p.done));
        assert!(get_process(&persistent).is_some_and(|p| !p.done));

        // The forward dependency clears too: once the job exits, the gated service goes.
        stop_process(&job, GRACE_MS);
        wait_for_test(&job, Duration::from_secs(10));
        assert_eq!(release_goal_resources(&[gated_uid]), vec![gated.clone()]);
        assert!(get_process(&gated).is_some_and(|p| p.done));

        // Nothing else was stopped by the final calls.
        assert!(get_process(&persistent).is_some_and(|p| !p.done));

        let _ = external.kill();
        let _ = external.wait();
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        reset();
        let _ = std::fs::remove_dir_all(&home);
    }
}
