//! Driver-side fencing and process-tree supervision for supervised worker commands.
//!
//! The Runtime grants a task lease with a fencing token; a worker driver must keep that
//! lease alive while its child command runs and stop the entire child tree as soon as the
//! lease is lost or the Runtime requests a cooperative pause. Unix children become session
//! and process-group leaders (`setsid`) so [`TerminationHandle`] can signal the whole group;
//! Windows children are terminated with `taskkill /T /F`.

use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tango_swarm::client::Client;

/// Default lease renewal period while a supervised child runs.
pub const RENEW_INTERVAL: Duration = Duration::from_secs(5);
/// Poll period for writer liveness/pause checks while a child writes.
pub const WRITER_CHECK_INTERVAL: Duration = Duration::from_millis(150);
/// Lease TTL requested on every renewal (matches the worker loop's previous setting).
pub const RENEW_TTL_MS: i64 = 30_000;
/// Grace between TERM and KILL when the driver terminates a child tree.
pub const TERMINATE_GRACE: Duration = Duration::from_secs(2);
/// Bound on one `lease.renew` RPC so a stalled Runtime cannot block shutdown forever.
const RENEW_TIMEOUT: Duration = Duration::from_secs(10);
/// Bound on writer-registration RPCs.
const WRITER_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct TerminationHandle {
    #[cfg(unix)]
    pgid: i32,
    #[cfg(not(unix))]
    pid: u32,
}

impl TerminationHandle {
    fn for_pid(pid: u32) -> Self {
        #[cfg(unix)]
        {
            Self { pgid: pid as i32 }
        }
        #[cfg(not(unix))]
        {
            Self { pid }
        }
    }

    /// TERM the child tree, wait up to `grace` for it to disappear, then KILL any survivors.
    pub fn terminate(&self, grace: Duration) {
        #[cfg(unix)]
        self.terminate_unix(grace);
        #[cfg(windows)]
        {
            let _ = grace;
            self.terminate_windows();
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = grace;
        }
    }

    #[cfg(unix)]
    fn terminate_unix(&self, grace: Duration) {
        if self.pgid <= 0 {
            return;
        }
        let _ = unsafe { libc::kill(-self.pgid, libc::SIGTERM) };
        let deadline = Instant::now() + grace;
        loop {
            if !self.unix_group_exists() {
                return;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            std::thread::sleep(remaining.min(Duration::from_millis(25)));
        }
        let _ = unsafe { libc::kill(-self.pgid, libc::SIGKILL) };
    }

    #[cfg(unix)]
    fn unix_group_exists(&self) -> bool {
        if self.pgid <= 0 {
            return false;
        }
        let rc = unsafe { libc::kill(-self.pgid, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    #[cfg(windows)]
    fn terminate_windows(&self) {
        let _ = Command::new("taskkill")
            .arg("/PID")
            .arg(self.pid.to_string())
            .args(["/T", "/F"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// A spawned child isolated into its own process group/tree and killable as a whole.
pub struct ManagedChild {
    child: Child,
    handle: TerminationHandle,
    pid: u32,
}

impl ManagedChild {
    /// Spawns `command` as a new process-group/session leader (Unix) so descendants can be
    /// terminated together with the child.
    pub fn spawn(mut command: Command) -> std::io::Result<Self> {
        prepare_process_group(&mut command);
        let child = command.spawn()?;
        let pid = child.id();
        Ok(Self {
            child,
            handle: TerminationHandle::for_pid(pid),
            pid,
        })
    }

    #[allow(dead_code)]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    #[cfg(unix)]
    #[allow(dead_code)]
    pub fn process_group_id(&self) -> Option<i32> {
        Some(self.pid as i32)
    }

    #[cfg(not(unix))]
    #[allow(dead_code)]
    pub fn process_group_id(&self) -> Option<i32> {
        None
    }

    pub fn termination_handle(&self) -> TerminationHandle {
        self.handle.clone()
    }

    pub fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    pub fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    pub fn wait(&mut self) -> std::io::Result<ExitStatus> {
        self.child.wait()
    }

    /// Terminates the whole child tree immediately while keeping the existing handle API.
    pub fn kill(&mut self) -> std::io::Result<()> {
        self.handle.terminate(Duration::ZERO);
        Ok(())
    }

    /// Terminates the whole child tree (TERM/grace/KILL on Unix, tree kill on Windows) and
    /// waits for the direct child to be reaped.
    #[allow(dead_code)]
    pub fn terminate_tree(&mut self, grace: Duration) -> std::io::Result<ExitStatus> {
        self.handle.terminate(grace);
        self.child.wait()
    }
}

#[cfg(unix)]
fn prepare_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: only async-signal-safe `setsid()` runs between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(windows)]
fn prepare_process_group(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    command.creation_flags(CREATE_NEW_PROCESS_GROUP);
}

#[cfg(not(any(unix, windows)))]
fn prepare_process_group(_command: &mut Command) {}

struct GuardShared {
    stop: AtomicBool,
    lost: AtomicBool,
    paused: AtomicBool,
    reason: Mutex<Option<String>>,
    wake_lock: Mutex<()>,
    wake: Condvar,
}

/// Monitors a worker lease in the background and terminates the attached child tree when the
/// lease renewal fails or the Runtime requests a pause.
///
/// `lost()` is true after either event (the guard can no longer vouch for write authority);
/// `pause_requested()` distinguishes a cooperative pause request from an RPC failure.
pub struct LeaseGuard {
    shared: Arc<GuardShared>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl LeaseGuard {
    /// Monitors a registered task writer: fast `worker.writerCheck` polls detect pause or
    /// revocation, and `lease.renew` keeps the lease alive every few seconds.
    pub fn start_registered(
        client: Arc<Client>,
        lease_id: &str,
        fencing_token: i64,
        ttl_ms: i64,
        writer_id: &str,
        interval: Duration,
        termination: TerminationHandle,
        grace: Duration,
    ) -> Self {
        let lease_id = lease_id.to_string();
        let writer_id = writer_id.to_string();
        let next_renew = std::sync::Mutex::new(Instant::now() + RENEW_INTERVAL);
        let valid_until =
            std::sync::Mutex::new(Instant::now() + Duration::from_millis(ttl_ms.max(1) as u64));
        let renew = move || -> Result<Value, String> {
            let now = Instant::now();
            let remaining = {
                let deadline = valid_until.lock().unwrap_or_else(|p| p.into_inner());
                deadline.saturating_duration_since(now)
            };
            if remaining.is_zero() {
                return Err("lease expired locally without a successful renewal".to_string());
            }
            let should_renew = {
                let mut next = next_renew.lock().unwrap_or_else(|p| p.into_inner());
                if now >= *next {
                    *next = now + RENEW_INTERVAL;
                    true
                } else {
                    false
                }
            };
            let timeout = if should_renew {
                remaining.min(RENEW_TIMEOUT)
            } else {
                remaining.min(Duration::from_secs(3))
            };
            let outcome = if should_renew {
                client
                    .request_with_timeout(
                        "lease.renew",
                        json!({
                            "leaseId": lease_id,
                            "fencingToken": fencing_token,
                            "ttlMs": ttl_ms,
                        }),
                        timeout,
                    )
                    .map_err(|error| error.to_string())
            } else {
                client
                    .request_with_timeout(
                        "worker.writerCheck",
                        json!({ "writerId": writer_id }),
                        timeout,
                    )
                    .map_err(|error| format!("writer check failed: {error}"))
                    .and_then(|checked| {
                        if checked.get("active").and_then(Value::as_bool) == Some(true) {
                            Ok(json!({ "leaseValid": true }))
                        } else {
                            Ok(checked)
                        }
                    })
            };
            if outcome.is_ok() {
                *valid_until.lock().unwrap_or_else(|p| p.into_inner()) =
                    Instant::now() + Duration::from_millis(ttl_ms.max(1) as u64);
            }
            outcome
        };
        let terminate = move || termination.terminate(grace);
        Self::start_with(interval, renew, terminate)
    }

    /// Monitors a review writer, which has no lease: `worker.writerCheck` must stay active.
    pub fn start_review(
        client: Arc<Client>,
        writer_id: &str,
        interval: Duration,
        termination: TerminationHandle,
        grace: Duration,
    ) -> Self {
        let writer_id = writer_id.to_string();
        let check = move || -> Result<Value, String> {
            let checked = client
                .request_with_timeout(
                    "worker.writerCheck",
                    json!({ "writerId": writer_id }),
                    RENEW_TIMEOUT,
                )
                .map_err(|error| format!("writer check failed: {error}"))?;
            if checked.get("active").and_then(Value::as_bool) == Some(true) {
                Ok(json!({ "leaseValid": true }))
            } else {
                Ok(checked)
            }
        };
        let terminate = move || termination.terminate(grace);
        Self::start_with(interval, check, terminate)
    }

    fn start_with<R, T>(interval: Duration, renew: R, terminate: T) -> Self
    where
        R: Fn() -> Result<Value, String> + Send + 'static,
        T: Fn() + Send + Sync + 'static,
    {
        let shared = Arc::new(GuardShared {
            stop: AtomicBool::new(false),
            lost: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            reason: Mutex::new(None),
            wake_lock: Mutex::new(()),
            wake: Condvar::new(),
        });
        let thread_shared = shared.clone();
        let terminate = Arc::new(terminate);
        let thread_terminate = Arc::clone(&terminate);
        let interval = interval.max(Duration::from_millis(1));
        let handle = std::thread::Builder::new()
            .name("swarm-lease-guard".to_string())
            .spawn(move || loop {
                if thread_shared.stop.load(Ordering::SeqCst) {
                    break;
                }
                match classify_renew(renew()) {
                    Ok(false) => {}
                    Ok(true) => {
                        thread_shared.paused.store(true, Ordering::SeqCst);
                        thread_shared.lost.store(true, Ordering::SeqCst);
                        *thread_shared
                            .reason
                            .lock()
                            .unwrap_or_else(|p| p.into_inner()) =
                            Some("lease pause requested by runtime".to_string());
                        thread_terminate();
                        break;
                    }
                    Err(reason) => {
                        thread_shared.lost.store(true, Ordering::SeqCst);
                        *thread_shared
                            .reason
                            .lock()
                            .unwrap_or_else(|p| p.into_inner()) = Some(reason);
                        thread_terminate();
                        break;
                    }
                }
                if thread_shared.stop.load(Ordering::SeqCst) {
                    break;
                }
                let guard = thread_shared
                    .wake_lock
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if !thread_shared.stop.load(Ordering::SeqCst) {
                    let _ = thread_shared
                        .wake
                        .wait_timeout(guard, interval)
                        .unwrap_or_else(|p| p.into_inner());
                }
            });
        let handle = match handle {
            Ok(handle) => Some(handle),
            Err(error) => {
                // Without a monitor we cannot prove the lease stays valid; stop the child
                // immediately so fail-closed does not leave it writing.
                shared.lost.store(true, Ordering::SeqCst);
                *shared.reason.lock().unwrap_or_else(|p| p.into_inner()) =
                    Some(format!("failed to start lease guard thread: {error}"));
                terminate();
                None
            }
        };
        Self {
            shared,
            handle: Mutex::new(handle),
        }
    }

    /// True when the lease is no longer usable for writes (RPC failure or pause request).
    pub fn lost(&self) -> bool {
        self.shared.lost.load(Ordering::SeqCst)
    }

    /// True specifically when the Runtime asked the worker to pause.
    pub fn pause_requested(&self) -> bool {
        self.shared.paused.load(Ordering::SeqCst)
    }

    pub fn reason(&self) -> Option<String> {
        self.shared
            .reason
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Stops monitoring and joins the poller. An in-flight renewal is still observed so a
    /// pause/loss that raced with child exit prevents a stale commit.
    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
        let handle = self.handle.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

fn classify_renew(result: Result<Value, String>) -> Result<bool, String> {
    match result {
        Err(error) => Err(format!("lease renewal failed: {error}")),
        Ok(value) => {
            if response_requests_pause(&value) {
                return Ok(true);
            }
            if value.get("leaseValid").and_then(Value::as_bool) == Some(false)
                || value.get("active").and_then(Value::as_bool) == Some(false)
                || value.get("valid").and_then(Value::as_bool) == Some(false)
                || value.get("lost").and_then(Value::as_bool) == Some(true)
            {
                return Err("lease rejected by runtime".to_string());
            }
            Ok(false)
        }
    }
}

/// Startup is stricter than the background writer check: a successful RPC must prove the exact
/// lease was extended. An empty or malformed success response is not write authority.
pub(crate) fn classify_initial_renewal(
    result: Result<Value, String>,
    expected_lease_id: &str,
    now_ms: i64,
) -> Result<bool, String> {
    let value = match result {
        Ok(value) => value,
        Err(error) => return Err(format!("lease renewal failed: {error}")),
    };
    match classify_renew(Ok(value.clone())) {
        Ok(false) => {}
        Ok(true) => return Ok(true),
        Err(reason) => return Err(reason),
    }
    if value.get("leaseId").and_then(Value::as_str) != Some(expected_lease_id) {
        return Err("lease renewal returned a mismatched lease id".into());
    }
    let expires_at = value
        .get("expiresAtMs")
        .and_then(Value::as_i64)
        .ok_or_else(|| "lease renewal response is missing expiresAtMs".to_string())?;
    if expires_at <= now_ms {
        return Err("lease renewal did not extend the lease expiry".into());
    }
    Ok(false)
}

fn response_requests_pause(value: &Value) -> bool {
    let nested = ["lease", "state"].iter().filter_map(|key| value.get(*key));
    std::iter::once(value).chain(nested).any(|candidate| {
        candidate
            .get("pauseRequested")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || candidate
                .get("pause_requested")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            || candidate
                .get("paused")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            || matches!(
                candidate.get("swarmState").and_then(Value::as_str),
                Some("pause_requested" | "paused")
            )
            || matches!(
                candidate.get("state").and_then(Value::as_str),
                Some("pause_requested")
            )
    })
}

/// Registration of a task or review writer before its child process may write.
///
/// The Runtime's `worker.writerBegin` is authoritative and fail closed: without a
/// successful registration the caller must not spawn the writer. `worker.writerEnd` is
/// sent when the process has stopped (or a spawn failed).
pub struct WriterRegistration {
    client: Arc<Client>,
    params: Value,
    writer_id: String,
    active: bool,
}

impl WriterRegistration {
    pub fn begin(
        client: Arc<Client>,
        swarm_id: &str,
        member_id: &str,
        task_id: &str,
        lease_id: &str,
        fencing_token: i64,
        pid: u32,
        process_group_id: Option<i32>,
    ) -> Result<Self, String> {
        let params = writer_params(
            swarm_id,
            member_id,
            task_id,
            lease_id,
            fencing_token,
            pid,
            process_group_id,
        );
        Self::begin_with_params(client, params)
    }

    pub fn begin_review(
        client: Arc<Client>,
        swarm_id: &str,
        member_id: &str,
        task_id: &str,
        pid: u32,
        process_group_id: Option<i32>,
    ) -> Result<Self, String> {
        let params = json!({
            "review": true,
            "swarmId": swarm_id,
            "memberId": member_id,
            "taskId": task_id,
            "pid": pid,
            "processGroupId": process_group_id,
        });
        Self::begin_with_params(client, params)
    }

    fn begin_with_params(client: Arc<Client>, mut params: Value) -> Result<Self, String> {
        let result = client
            .request_with_timeout("worker.writerBegin", params.clone(), WRITER_TIMEOUT)
            .map_err(|error| format!("writer registration refused: {error}"))?;
        let writer_id = result
            .get("writerId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "writer registration response omitted writerId".to_string())?
            .to_string();
        params["writerId"] = json!(writer_id);
        Ok(Self {
            client,
            params,
            writer_id,
            active: true,
        })
    }

    pub fn writer_id(&self) -> &str {
        &self.writer_id
    }

    /// Confirms that the Runtime still accepts this writer right before committing or
    /// recording deliverables. A refused check means no stale output may be published.
    pub fn still_active(&self, client: &Client) -> bool {
        client
            .request_with_timeout(
                "worker.writerCheck",
                json!({ "writerId": self.writer_id }),
                WRITER_TIMEOUT,
            )
            .ok()
            .is_some_and(|value| {
                value.get("active").and_then(Value::as_bool) == Some(true)
                    && !response_requests_pause(&value)
            })
    }

    /// Sends `worker.writerEnd` once. Subsequent calls and `Drop` are no-ops.
    pub fn end(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let _ = self.client.request_with_timeout(
            "worker.writerEnd",
            self.params.clone(),
            WRITER_TIMEOUT,
        );
    }
}

impl Drop for WriterRegistration {
    fn drop(&mut self) {
        self.end();
    }
}

fn writer_params(
    swarm_id: &str,
    member_id: &str,
    task_id: &str,
    lease_id: &str,
    fencing_token: i64,
    pid: u32,
    process_group_id: Option<i32>,
) -> Value {
    json!({
        "swarmId": swarm_id,
        "memberId": member_id,
        "taskId": task_id,
        "leaseId": lease_id,
        "fencingToken": fencing_token,
        "pid": pid,
        "processGroupId": process_group_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn wait_for(condition: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if condition() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn renew_error_marks_lost_and_terminates_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let terminations = Arc::new(AtomicUsize::new(0));
        let calls_thread = calls.clone();
        let terminations_thread = terminations.clone();
        let mut guard = LeaseGuard::start_with(
            Duration::from_millis(10),
            move || {
                let n = calls_thread.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Ok(json!({ "leaseId": "l1", "expiresAtMs": 123 }))
                } else {
                    Err("CONFLICT: stale lease".to_string())
                }
            },
            move || {
                terminations_thread.fetch_add(1, Ordering::SeqCst);
            },
        );
        assert!(wait_for(|| guard.lost()));
        assert!(!guard.pause_requested());
        assert!(guard
            .reason()
            .unwrap_or_default()
            .contains("lease renewal failed"));
        assert_eq!(terminations.load(Ordering::SeqCst), 1);
        assert!(calls.load(Ordering::SeqCst) >= 2);
        guard.stop();
    }

    #[test]
    fn pause_requested_marks_paused_and_terminates() {
        for response in [
            json!({ "leaseId": "l1", "pauseRequested": true }),
            json!({ "leaseId": "l1", "swarmState": "pause_requested" }),
            json!({ "leaseId": "l1", "lease": { "pauseRequested": true } }),
        ] {
            let terminations = Arc::new(AtomicUsize::new(0));
            let terminations_thread = terminations.clone();
            let response_thread = response.clone();
            let mut guard = LeaseGuard::start_with(
                Duration::from_millis(10),
                move || Ok(response_thread.clone()),
                move || {
                    terminations_thread.fetch_add(1, Ordering::SeqCst);
                },
            );
            assert!(
                wait_for(|| guard.pause_requested()),
                "pause not detected for {response}"
            );
            assert!(guard.lost());
            assert_eq!(terminations.load(Ordering::SeqCst), 1);
            guard.stop();
        }
    }

    #[test]
    fn healthy_renewal_does_not_terminate() {
        let terminations = Arc::new(AtomicUsize::new(0));
        let terminations_thread = terminations.clone();
        let mut guard = LeaseGuard::start_with(
            Duration::from_millis(10),
            move || Ok(json!({ "leaseId": "l1", "expiresAtMs": 99 })),
            move || {
                terminations_thread.fetch_add(1, Ordering::SeqCst);
            },
        );
        std::thread::sleep(Duration::from_millis(60));
        assert!(!guard.lost());
        assert!(!guard.pause_requested());
        assert_eq!(terminations.load(Ordering::SeqCst), 0);
        guard.stop();
    }

    #[test]
    fn initial_renewal_requires_matching_lease_and_future_expiry() {
        let valid = json!({"leaseId":"l1","expiresAtMs":2000});
        assert_eq!(
            classify_initial_renewal(Ok(valid), "l1", 1000).unwrap(),
            false
        );
        for bad in [
            json!({}),
            json!({"leaseId":"other","expiresAtMs":2000}),
            json!({"leaseId":"l1"}),
            json!({"leaseId":"l1","expiresAtMs":1000}),
        ] {
            let err = classify_initial_renewal(Ok(bad.clone()), "l1", 1000)
                .expect_err(&format!("malformed renewal must fail closed: {bad}"));
            assert!(!err.is_empty());
        }
        let paused = json!({"leaseId":"l1","expiresAtMs":1000,"pauseRequested":true});
        assert_eq!(
            classify_initial_renewal(Ok(paused), "l1", 1000).unwrap(),
            true
        );
    }

    #[test]
    fn writer_params_carry_fenced_identity_and_tree() {
        let params = writer_params("s1", "m1", "t1", "l1", 7, 4242, Some(4242));
        assert_eq!(params["swarmId"], "s1");
        assert_eq!(params["memberId"], "m1");
        assert_eq!(params["taskId"], "t1");
        assert_eq!(params["leaseId"], "l1");
        assert_eq!(params["fencingToken"], 7);
        assert_eq!(params["pid"], 4242);
        assert_eq!(params["processGroupId"], 4242);
    }

    #[cfg(unix)]
    #[test]
    fn managed_child_terminates_descendant_process_tree() {
        use std::io::Write;
        let unique = format!(
            "tango-swarm-tree-{}-{}",
            std::process::id(),
            tango_swarm::util::uuid_v4()
        );
        let pid_file = std::env::temp_dir().join(unique);
        let script = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(script)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut child = ManagedChild::spawn(cmd).unwrap();
        let child_pid = child.pid();
        assert_eq!(child.process_group_id(), Some(child_pid as i32));
        let descendant_pid = wait_for(|| {
            std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
                .map(|pid| {
                    // Verify the descendant belongs to the child's process group.
                    unsafe { libc::getpgid(pid) == child_pid as i32 }
                })
                .unwrap_or(false)
        });
        assert!(
            descendant_pid,
            "descendant never entered child process group"
        );
        let descendant = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap();
        let status = child.terminate_tree(Duration::from_millis(300)).unwrap();
        assert!(!status.success());
        let gone = wait_for(|| unsafe { libc::kill(descendant, 0) == -1 });
        let _ = std::fs::remove_file(&pid_file);
        assert!(gone, "descendant {descendant} survived tree termination");
        // Silence unused import warning on platforms where clone trait matters.
        let _ = std::io::sink().write_all(b"");
    }
}
