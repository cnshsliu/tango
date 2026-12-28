//! Runtime lifecycle: single-instance locks, metadata, auth token, startup,
//! idle exit, graceful shutdown, and process signals.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::backup::{create_backup, list_backups, BackupKind, BackupState};
use crate::config::SwarmConfig;
use crate::engine::{Engine, EngineHandle, SharedState};
use crate::events::{Actor, NewEvent};
use crate::ipc::PlatformListener;
use crate::paths::{restrict_file_permissions, restrict_root_permissions, Endpoint, SwarmRoot};
use crate::protocol::{PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS};
use crate::server::{self, ServerState};
use crate::store::migrations::{MIGRATIONS, SCHEMA_VERSION_LATEST};
use crate::store::{Store, StoreError};
use crate::supervisor::{recover_orphaned_processes, Supervisor};
use crate::util::{now_ms, uuid_v4};

const IDLE_TICK: Duration = Duration::from_millis(50);
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(10);
const CONNECTION_CLOSE_WAIT: Duration = Duration::from_millis(500);
/// Upper bound for `runtime.shutdown {graceMs}` and configured draining. Grace
/// is a maximum wait, so clamping only caps a stalled drain and keeps deadline
/// arithmetic bounded.
pub const MAX_SHUTDOWN_GRACE_MS: u64 = 300_000;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum LockError {
    Held,
    Io(std::io::Error),
}

impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LockError::Held => f.write_str("lock is held by another process"),
            LockError::Io(e) => write!(f, "lock i/o error: {e}"),
        }
    }
}

impl std::error::Error for LockError {}

impl From<std::io::Error> for LockError {
    fn from(error: std::io::Error) -> Self {
        LockError::Io(error)
    }
}

#[derive(Debug, Clone)]
pub enum ServerError {
    AlreadyRunning,
    InsecurePermissions(String),
    InvalidToken(String),
    Io(String),
    Store(String),
    Bind(String),
    Config(String),
    Upgrade(String),
    Internal(String),
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServerError::AlreadyRunning => f.write_str("runtime is already running for this root"),
            ServerError::InsecurePermissions(m) => write!(f, "insecure permissions: {m}"),
            ServerError::InvalidToken(m) => write!(f, "invalid auth token: {m}"),
            ServerError::Io(m) => write!(f, "i/o error: {m}"),
            ServerError::Store(m) => write!(f, "store error: {m}"),
            ServerError::Bind(m) => write!(f, "ipc bind error: {m}"),
            ServerError::Config(m) => write!(f, "config error: {m}"),
            ServerError::Upgrade(m) => write!(f, "upgrade error: {m}"),
            ServerError::Internal(m) => write!(f, "internal error: {m}"),
        }
    }
}

impl std::error::Error for ServerError {}

impl From<StoreError> for ServerError {
    fn from(error: StoreError) -> Self {
        ServerError::Store(error.to_string())
    }
}

fn io_err(context: &str, error: std::io::Error) -> ServerError {
    ServerError::Io(format!("{context}: {error}"))
}

// ---------------------------------------------------------------------------
// Root lock
// ---------------------------------------------------------------------------

/// Exclusive OS-level lock on `runtime.lock` (or `start.lock`). The lock lives
/// as long as this value; dropping it releases the lock but never deletes the
/// lock file.
pub struct RootLock {
    file: File,
    #[allow(dead_code)]
    path: PathBuf,
    #[cfg(windows)]
    overlapped: Box<windows_sys::Win32::System::IO::OVERLAPPED>,
}

impl RootLock {
    /// Locks `runtime.lock`: the single-instance runtime lock.
    pub fn acquire(root: &SwarmRoot) -> Result<Self, LockError> {
        Self::acquire_file(&root.runtime_lock())
    }

    /// Locks `start.lock`: the short-lived connect-or-start guard.
    pub fn acquire_start(root: &SwarmRoot) -> Result<Self, LockError> {
        std::fs::create_dir_all(root.path())?;
        let _ = restrict_root_permissions(root.path());
        Self::acquire_file(&root.start_lock())
    }

    fn acquire_file(path: &Path) -> Result<Self, LockError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let mut opts = OpenOptions::new();
        opts.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        // On Windows the lock file uses the default share mode; exclusivity
        // comes from LockFileEx below, so open() never fails with a sharing
        // violation before LockFileEx can report the held lock.
        let file = match opts.open(path) {
            Ok(file) => file,
            Err(error) => {
                #[cfg(windows)]
                {
                    // ERROR_SHARING_VIOLATION (32) / ERROR_LOCK_VIOLATION (33)
                    if matches!(error.raw_os_error(), Some(32) | Some(33)) {
                        return Err(LockError::Held);
                    }
                }
                return Err(LockError::Io(error));
            }
        };
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                let error = std::io::Error::last_os_error();
                if matches!(
                    error.raw_os_error(),
                    Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
                ) {
                    return Err(LockError::Held);
                }
                return Err(LockError::Io(error));
            }
            Ok(Self {
                file,
                path: path.to_path_buf(),
            })
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
            };
            use windows_sys::Win32::System::IO::OVERLAPPED;
            let mut overlapped: Box<OVERLAPPED> = Box::new(unsafe { std::mem::zeroed() });
            let ok = unsafe {
                LockFileEx(
                    file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
                    LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                    0,
                    1,
                    0,
                    &mut *overlapped,
                )
            };
            if ok == 0 {
                let error = std::io::Error::last_os_error();
                // ERROR_SHARING_VIOLATION (32) / ERROR_LOCK_VIOLATION (33)
                if matches!(error.raw_os_error(), Some(32) | Some(33)) {
                    return Err(LockError::Held);
                }
                return Err(LockError::Io(error));
            }
            Ok(Self {
                file,
                path: path.to_path_buf(),
                overlapped,
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            Ok(Self {
                file,
                path: path.to_path_buf(),
            })
        }
    }
}

impl Drop for RootLock {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
            unsafe {
                UnlockFileEx(
                    self.file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
                    0,
                    1,
                    0,
                    &mut *self.overlapped,
                );
            }
        }
        // On Unix closing the file (when `file` drops) releases the flock.
        let _ = &self.file;
    }
}

// ---------------------------------------------------------------------------
// Runtime metadata
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeMeta {
    pub protocol_version: u32,
    pub schema_version: i64,
    pub runtime_version: String,
    pub runtime_id: String,
    pub pid: u32,
    pub started_at_ms: i64,
    pub endpoint: String,
    pub auth_token_file: String,
}

// ---------------------------------------------------------------------------
// Shutdown signal
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct ShutdownDecision {
    requested: bool,
    grace_ms: Option<u64>,
    exit_code: i32,
}

/// Cross-thread shutdown request: first request wins (grace + exit code).
pub struct ShutdownSignal {
    state: Mutex<ShutdownDecision>,
}

impl ShutdownSignal {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(ShutdownDecision {
                requested: false,
                grace_ms: None,
                exit_code: 0,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ShutdownDecision> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Requests shutdown. `grace_ms = None` means "use the configured default".
    /// The first request decides the exit code and grace period; the decision
    /// is published atomically together with `requested = true`.
    pub fn request(&self, grace_ms: Option<u64>, exit_code: i32) {
        let mut state = self.lock();
        if !state.requested {
            state.grace_ms = grace_ms;
            state.exit_code = exit_code;
            state.requested = true;
        }
    }

    pub fn is_requested(&self) -> bool {
        self.lock().requested
    }

    pub fn exit_code(&self) -> i32 {
        self.lock().exit_code
    }

    /// `Some(ms)` if a grace was given, `None` for the configured default.
    pub fn grace_ms(&self) -> Option<u64> {
        self.lock().grace_ms
    }
}

impl Default for ShutdownSignal {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Process signal flags
// ---------------------------------------------------------------------------

static EXTERNAL_FLAG_ARC: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);
static EXTERNAL_FLAG_PTR: AtomicPtr<AtomicBool> = AtomicPtr::new(std::ptr::null_mut());

fn set_external_flag(flag: Arc<AtomicBool>) -> Arc<AtomicBool> {
    flag.store(false, Ordering::SeqCst);
    EXTERNAL_FLAG_PTR.store(Arc::as_ptr(&flag) as *mut AtomicBool, Ordering::SeqCst);
    *EXTERNAL_FLAG_ARC.lock().unwrap_or_else(|p| p.into_inner()) = Some(flag.clone());
    flag
}

fn external_signal() -> bool {
    EXTERNAL_FLAG_ARC
        .lock()
        .map(|guard| {
            guard
                .as_ref()
                .map(|flag| flag.load(Ordering::SeqCst))
                .unwrap_or(false)
        })
        .unwrap_or(false)
}

/// Async-signal-safe flag flip used by the OS signal/console handlers.
fn signal_hit() {
    let ptr = EXTERNAL_FLAG_PTR.load(Ordering::SeqCst);
    if !ptr.is_null() {
        unsafe {
            (*ptr).store(true, Ordering::SeqCst);
        }
    }
}

#[cfg(unix)]
extern "C" fn on_termination_signal(_sig: libc::c_int) {
    signal_hit();
}

/// Installs process-level shutdown handlers: SIGTERM/SIGINT on Unix, a console
/// control handler on Windows. The returned flag becomes true when a signal is
/// received; `serve` observes the same flag.
pub fn install_shutdown_flags() -> Arc<AtomicBool> {
    let flag = set_external_flag(Arc::new(AtomicBool::new(false)));
    #[cfg(unix)]
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_termination_signal as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_flags = libc::SA_RESTART;
        libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{BOOL, TRUE};
        use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
        unsafe extern "system" fn console_handler(_ctrl: u32) -> BOOL {
            signal_hit();
            TRUE
        }
        unsafe {
            SetConsoleCtrlHandler(Some(console_handler), TRUE);
        }
    }
    flag
}

// ---------------------------------------------------------------------------
// Runtime log (structured JSONL in <root>/logs/runtime.log)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct RuntimeLog {
    path: PathBuf,
    level: u8,
    file: Arc<Mutex<Option<File>>>,
}

fn level_rank(level: &str) -> u8 {
    match level {
        "error" => 1,
        "warn" => 2,
        "info" => 3,
        "debug" => 4,
        _ => 3,
    }
}

impl RuntimeLog {
    pub fn open(root: &SwarmRoot, log_level: &str) -> Self {
        Self {
            path: root.path().join("logs").join("runtime.log"),
            level: level_rank(log_level),
            file: Arc::new(Mutex::new(None)),
        }
    }

    fn write(&self, level: &str, rank: u8, event: &str, fields: Value) {
        if rank > self.level {
            return;
        }
        let mut line = Map::new();
        line.insert("ts".into(), json!(now_ms()));
        line.insert("level".into(), json!(level));
        line.insert("event".into(), json!(event));
        if let Value::Object(map) = fields {
            for (k, v) in map {
                line.insert(k, v);
            }
        }
        let text = match serde_json::to_string(&Value::Object(line)) {
            Ok(text) => text,
            Err(_) => return,
        };
        let mut guard = self.file.lock().unwrap_or_else(|p| p.into_inner());
        if guard.is_none() {
            if let Some(parent) = self.path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let mut opts = OpenOptions::new();
            opts.create(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            if let Ok(file) = opts.open(&self.path) {
                let _ = restrict_file_permissions(&self.path, 0o600);
                *guard = Some(file);
            }
        }
        if let Some(file) = guard.as_mut() {
            let _ = file.write_all(text.as_bytes());
            let _ = file.write_all(b"\n");
            let _ = file.flush();
        }
    }

    pub fn error(&self, event: &str, fields: Value) {
        self.write("error", 1, event, fields);
    }

    pub fn warn(&self, event: &str, fields: Value) {
        self.write("warn", 2, event, fields);
    }

    pub fn info(&self, event: &str, fields: Value) {
        self.write("info", 3, event, fields);
    }

    pub fn debug(&self, event: &str, fields: Value) {
        self.write("debug", 4, event, fields);
    }
}

// ---------------------------------------------------------------------------
// Idle tracking
// ---------------------------------------------------------------------------

/// Tracks how long the runtime has been continuously idle. Read-only queries
/// (`status`, `ping`) never refresh the timer.
pub struct IdleTracker {
    idle_seconds: u64,
    idle: bool,
    idle_since_ms: Option<i64>,
}

impl IdleTracker {
    pub fn new(idle_seconds: u64) -> Self {
        Self {
            idle_seconds,
            idle: false,
            idle_since_ms: None,
        }
    }

    /// Updates the idle state at fake or real time `now_ms`. A false -> true
    /// transition starts the timer; staying idle keeps the original start.
    pub fn set_idle(&mut self, idle: bool, now_ms: i64) {
        if !idle {
            self.idle = false;
            self.idle_since_ms = None;
        } else if !self.idle {
            self.idle = true;
            self.idle_since_ms = Some(now_ms);
        }
    }

    /// Read-only requests deliberately do not touch the idle timer.
    pub fn read_only_query(&mut self, _now_ms: i64) {}

    pub fn should_exit(&self, now_ms: i64) -> bool {
        if self.idle_seconds == 0 {
            return false;
        }
        match self.idle_since_ms {
            Some(since) => {
                let threshold = (self.idle_seconds as i64).saturating_mul(1000);
                now_ms.saturating_sub(since) >= threshold
            }
            None => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Server options and workload gate
// ---------------------------------------------------------------------------

pub trait WorkloadGate: Send + Sync {
    fn is_idle(&self) -> bool;
}

pub struct AlwaysIdle;

impl WorkloadGate for AlwaysIdle {
    fn is_idle(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SubscriptionLimits {
    pub max_frames: usize,
    pub max_bytes: usize,
}

impl Default for SubscriptionLimits {
    fn default() -> Self {
        Self {
            max_frames: 2048,
            max_bytes: 4 * 1024 * 1024,
        }
    }
}

pub struct ServerOptions {
    pub root: SwarmRoot,
    pub config: SwarmConfig,
    pub idle_gate: Option<Arc<dyn WorkloadGate>>,
    pub exit_code_channel: Option<Sender<i32>>,
    pub subscription_limits: SubscriptionLimits,
    /// Overrides `backup_every_minutes` for tests and deterministic scheduling.
    pub auto_backup_interval: Option<Duration>,
    /// Overrides `upgrade_check_seconds` for idle upgrade adoption tests.
    pub upgrade_check_interval: Option<Duration>,
}

impl ServerOptions {
    pub fn new(root: SwarmRoot, config: SwarmConfig) -> Self {
        Self {
            root,
            config,
            idle_gate: None,
            exit_code_channel: None,
            subscription_limits: SubscriptionLimits::default(),
            auto_backup_interval: None,
            upgrade_check_interval: None,
        }
    }
}

pub struct ShutdownOutcome {
    pub exit_code: i32,
}

// ---------------------------------------------------------------------------
// RunningServer
// ---------------------------------------------------------------------------

pub struct RunningServer {
    root: SwarmRoot,
    endpoint: Endpoint,
    signal: Arc<ShutdownSignal>,
    engine: EngineHandle,
    supervisor: Arc<Supervisor>,
    join: Option<JoinHandle<Result<ShutdownOutcome, ServerError>>>,
}

impl RunningServer {
    pub fn start(opts: ServerOptions) -> Result<Self, ServerError> {
        opts.config
            .validate()
            .map_err(|e| ServerError::Config(e.to_string()))?;
        let root = opts.root.clone();
        let endpoint = root.endpoint();
        let signal = Arc::new(ShutdownSignal::new());
        let (ready_tx, ready_rx) =
            mpsc::channel::<Result<(EngineHandle, Arc<Supervisor>), ServerError>>();
        let thread_signal = signal.clone();
        let join = std::thread::Builder::new()
            .name("swarm-runtime".into())
            .spawn(move || run_server(opts, thread_signal, Some(ready_tx)))
            .map_err(|e| ServerError::Internal(format!("spawn server thread: {e}")))?;
        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok((engine, supervisor))) => Ok(Self {
                root,
                endpoint,
                signal,
                engine,
                supervisor,
                join: Some(join),
            }),
            Ok(Err(error)) => {
                let _ = join.join();
                Err(error)
            }
            Err(_) => {
                signal.request(Some(0), 1);
                let _ = join.join();
                Err(ServerError::Internal(
                    "server did not become ready within 10s".into(),
                ))
            }
        }
    }

    pub fn supervisor(&self) -> Arc<Supervisor> {
        self.supervisor.clone()
    }

    pub fn wait(mut self) -> Result<ShutdownOutcome, ServerError> {
        match self.join.take() {
            Some(join) => join
                .join()
                .unwrap_or_else(|_| Err(ServerError::Internal("server thread panicked".into()))),
            None => Ok(ShutdownOutcome { exit_code: 0 }),
        }
    }

    pub fn request_shutdown(&self, grace_ms: Option<u64>, exit_code: i32) {
        self.engine.shared().start_draining();
        self.signal.request(grace_ms, exit_code);
    }

    pub fn root(&self) -> &SwarmRoot {
        &self.root
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn is_shutting_down(&self) -> bool {
        self.signal.is_requested()
    }

    /// Appends a runtime event through the Engine thread and returns its seq.
    pub fn emit_event(&self, kind: &str, payload: Value) -> Result<u64, ServerError> {
        self.engine
            .emit(Actor::runtime(), NewEvent::new(kind, payload), now_ms())
            .map_err(ServerError::Internal)
    }
}

/// Runs the runtime in the calling thread until shutdown (signal, idle exit, or
/// `runtime.shutdown` RPC) completes.
pub fn serve(opts: ServerOptions) -> Result<ShutdownOutcome, ServerError> {
    opts.config
        .validate()
        .map_err(|e| ServerError::Config(e.to_string()))?;
    let signal = Arc::new(ShutdownSignal::new());
    run_server(opts, signal, None)
}

// ---------------------------------------------------------------------------
// Startup helpers
// ---------------------------------------------------------------------------

/// Removes runtime.json and the socket path on drop unless explicitly
/// disarmed. Always used while the root lock is held.
struct CleanupGuard {
    root: SwarmRoot,
    endpoint: Endpoint,
    armed: bool,
}

impl CleanupGuard {
    fn new(root: &SwarmRoot, endpoint: &Endpoint) -> Self {
        Self {
            root: root.clone(),
            endpoint: endpoint.clone(),
            armed: true,
        }
    }

    fn cleanup(&mut self) {
        if !self.armed {
            return;
        }
        let _ = std::fs::remove_file(self.root.runtime_meta());
        remove_endpoint_file(&self.endpoint);
        self.armed = false;
    }
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[cfg(unix)]
fn remove_endpoint_file(endpoint: &Endpoint) {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    if let Endpoint::Unix(path) = endpoint {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if meta.file_type().is_socket() && meta.uid() == unsafe { libc::getuid() } {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

#[cfg(not(unix))]
fn remove_endpoint_file(_endpoint: &Endpoint) {
    // Named pipes disappear when their handle closes; nothing to unlink.
}

/// Removes a stale socket file left by a crashed runtime. The root lock is
/// held, so no live owner can exist. Refuses to touch paths owned by another
/// user or non-socket files.
#[cfg(unix)]
fn remove_stale_endpoint(endpoint: &Endpoint) -> Result<(), ServerError> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let Endpoint::Unix(path) = endpoint else {
        return Err(ServerError::Bind(
            "unix transport requires a unix endpoint".into(),
        ));
    };
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                return Err(ServerError::Bind(
                    "endpoint path exists and is not a socket".into(),
                ));
            }
            if meta.uid() != unsafe { libc::getuid() } {
                return Err(ServerError::InsecurePermissions(
                    "endpoint path is owned by another user".into(),
                ));
            }
            std::fs::remove_file(path).map_err(|e| io_err("failed to remove stale socket", e))?;
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err("failed to inspect endpoint path", e)),
    }
}

#[cfg(not(unix))]
fn remove_stale_endpoint(_endpoint: &Endpoint) -> Result<(), ServerError> {
    Ok(())
}

fn is_valid_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Loads `auth.token` or creates it with 32 random bytes (64 hex chars). Never
/// rotates an existing token; refuses insecure permissions instead of relaxing
/// them.
fn load_or_create_token(root: &SwarmRoot) -> Result<String, ServerError> {
    let path = root.auth_token();
    match std::fs::symlink_metadata(&path) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return Err(ServerError::InsecurePermissions(
                    "auth.token must be a regular file".into(),
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                if meta.uid() != unsafe { libc::getuid() } {
                    return Err(ServerError::InsecurePermissions(
                        "auth.token is owned by another user".into(),
                    ));
                }
                let mode = meta.permissions().mode() & 0o777;
                if mode & 0o077 != 0 {
                    return Err(ServerError::InsecurePermissions(format!(
                        "auth.token has mode {mode:o}; expected 0600 (run: chmod 600 auth.token)"
                    )));
                }
            }
            #[cfg(windows)]
            {
                let restricted = crate::win_acl::is_current_user_only(&path)
                    .map_err(|e| io_err("failed to inspect auth.token ACL", e))?;
                if !restricted {
                    return Err(ServerError::InsecurePermissions(
                        "auth.token ACL is not restricted to the current user".into(),
                    ));
                }
            }
            let text = std::fs::read_to_string(&path)
                .map_err(|e| io_err("failed to read auth.token", e))?;
            let token = text.trim().to_string();
            if !is_valid_token(&token) {
                return Err(ServerError::InvalidToken(
                    "auth.token must contain 64 hex characters".into(),
                ));
            }
            Ok(token)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut bytes = [0u8; 32];
            getrandom::getrandom(&mut bytes)
                .map_err(|e| ServerError::Internal(format!("randomness unavailable: {e}")))?;
            let token = crate::paths::hex(&bytes);
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts
                .open(&path)
                .map_err(|e| io_err("failed to create auth.token", e))?;
            file.write_all(token.as_bytes())
                .map_err(|e| io_err("failed to write auth.token", e))?;
            file.sync_all()
                .map_err(|e| io_err("failed to sync auth.token", e))?;
            restrict_file_permissions(&path, 0o600)
                .map_err(|e| io_err("failed to restrict auth.token permissions", e))?;
            Ok(token)
        }
        Err(e) => Err(io_err("failed to inspect auth.token", e)),
    }
}

fn is_uuid_v4(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, b) in bytes.iter().enumerate() {
        match i {
            8 | 13 | 18 | 23 => {
                if *b != b'-' {
                    return false;
                }
            }
            14 => {
                if *b != b'4' {
                    return false;
                }
            }
            19 => {
                if !matches!(*b, b'8' | b'9' | b'a' | b'b' | b'A' | b'B') {
                    return false;
                }
            }
            _ => {
                if !b.is_ascii_hexdigit() {
                    return false;
                }
            }
        }
    }
    true
}

/// Atomically writes `runtime.json`: temp file in the root, write, fsync,
/// rename over the destination, fsync the parent directory on Unix.
fn write_runtime_meta(root: &SwarmRoot, meta: &RuntimeMeta) -> Result<(), ServerError> {
    let dest = root.runtime_meta();
    let tmp = root.path().join(format!(
        "runtime.json.tmp-{}-{}",
        std::process::id(),
        uuid_v4()
    ));
    let body = serde_json::to_vec(meta)
        .map_err(|e| ServerError::Internal(format!("serialize runtime.json: {e}")))?;
    let result = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(&body)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, &dest)?;
        #[cfg(unix)]
        {
            if let Ok(dir) = File::open(root.path()) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(io_err("failed to write runtime.json", error));
    }
    Ok(())
}

fn open_store(root: &SwarmRoot) -> Result<(Store, String, i64), ServerError> {
    let mut store = Store::open(&root.db_path(), SCHEMA_VERSION_LATEST)?;
    let current_schema = store.schema_version()?;
    if current_schema > 0 && current_schema < SCHEMA_VERSION_LATEST {
        create_backup(
            root,
            BackupKind::BeforeMigration,
            now_ms(),
            env!("CARGO_PKG_VERSION"),
            current_schema,
        )
        .map_err(|e| ServerError::Store(format!("pre-migration backup failed: {e}")))?;
    }
    store.migrate()?;
    let schema_version = store.schema_version()?;
    if schema_version != SCHEMA_VERSION_LATEST {
        return Err(ServerError::Store(format!(
            "schema version {schema_version} does not match supported {SCHEMA_VERSION_LATEST}"
        )));
    }
    let runtime_id = match store.meta_get("runtime_id")? {
        Some(existing) => {
            if !is_uuid_v4(&existing) {
                return Err(ServerError::Store(
                    "runtime_meta.runtime_id is not a valid UUID".into(),
                ));
            }
            existing
        }
        None => {
            let id = uuid_v4();
            store.meta_set("runtime_id", &id)?;
            id
        }
    };
    Ok((store, runtime_id, schema_version))
}

// ---------------------------------------------------------------------------
// Server run loop
// ---------------------------------------------------------------------------

fn run_server(
    opts: ServerOptions,
    signal: Arc<ShutdownSignal>,
    ready: Option<Sender<Result<(EngineHandle, Arc<Supervisor>), ServerError>>>,
) -> Result<ShutdownOutcome, ServerError> {
    let notify_error =
        |ready: &Option<Sender<Result<(EngineHandle, Arc<Supervisor>), ServerError>>>,
         error: &ServerError| {
            if let Some(tx) = ready {
                let _ = tx.send(Err(error.clone()));
            }
        };
    let root = opts.root.clone();
    let endpoint = root.endpoint();
    let log = RuntimeLog::open(&root, &opts.config.log_level);

    // 1. Directories and the single-instance lock.
    if let Err(e) = root.ensure_dirs() {
        let error = io_err("failed to create root directories", e);
        notify_error(&ready, &error);
        return Err(error);
    }
    let lock = match RootLock::acquire(&root) {
        Ok(lock) => lock,
        Err(LockError::Held) => {
            // Spec §3.2 also describes probing runtime.json and handshaking when
            // the lock is held; M0 treats a held runtime.lock as "another live
            // instance owns the root" (it may still be draining), returns
            // AlreadyRunning, and lets connect-or-start retry/probe until that
            // owner is ready or exits.
            let error = ServerError::AlreadyRunning;
            notify_error(&ready, &error);
            return Err(error);
        }
        Err(LockError::Io(e)) => {
            let error = io_err("failed to acquire runtime lock", e);
            notify_error(&ready, &error);
            return Err(error);
        }
    };

    // 2. Cleanup guard armed; remove stale metadata/socket while holding lock.
    let mut guard = CleanupGuard::new(&root, &endpoint);
    let startup = (|| -> Result<
        (
            PlatformListener,
            EngineHandle,
            Arc<Supervisor>,
            JoinHandle<()>,
            Option<JoinHandle<()>>,
            Option<JoinHandle<()>>,
            JoinHandle<()>,
            String,
        ),
        ServerError,
    > {
        let _ = std::fs::remove_file(root.runtime_meta());
        remove_stale_endpoint(&endpoint)?;

        // 3. Auth token.
        let token = load_or_create_token(&root)?;

        // 3b. Pending upgrade boot path (protocol guard, migration, rollback).
        let boot_outcome = crate::upgrade::run_pending_boot(
            &root,
            env!("CARGO_PKG_VERSION"),
            PROTOCOL_VERSION,
            SUPPORTED_PROTOCOL_VERSIONS,
            MIGRATIONS,
            now_ms(),
        )
        .map_err(|e| ServerError::Upgrade(e.to_string()))?;
        if let Some(outcome) = boot_outcome {
            log.info(
                "runtime.upgrade_boot",
                json!({ "result": format!("{:?}", outcome.result) }),
            );
        }

        // 4-5. Store, migrations, runtime id.
        let (mut store, runtime_id, schema_version) = open_store(&root)?;
        let recovered = recover_orphaned_processes(&mut store, now_ms())
            .map_err(|e| ServerError::Store(format!("orphan recovery failed: {e}")))?;
        if !recovered.is_empty() {
            log.info(
                "runtime.orphans_recovered",
                json!({ "count": recovered.len() }),
            );
        }
        let epoch_now = now_ms();
        let invalidated = crate::collab::begin_runtime_lease_epoch(&mut store, epoch_now)
            .map_err(|e| ServerError::Store(format!("lease epoch bump failed: {e}")))?;
        // Before accepting any new IPC, retire all pre-restart gateway capabilities.
        store
            .write_tx_with_events(Actor::runtime(), epoch_now, |tx| {
                let mut events = Vec::new();
                let count = crate::remote::invalidate_gateway_sessions(tx, epoch_now, &mut events)
                    .map_err(|error| crate::store::StoreError::Invalid(error.message))?;
                Ok((count, events))
            })
            .map_err(|e| ServerError::Store(format!("remote session invalidation failed: {e}")))?;
        if invalidated > 0 {
            log.info(
                "runtime.leases_invalidated_on_restart",
                json!({ "count": invalidated }),
            );
        }

        // 6. Bind IPC.
        let listener = PlatformListener::bind(&endpoint)
            .map_err(|e| ServerError::Bind(e.to_string()))?;

        // 7. Runtime metadata (atomic write).
        let started_at_ms = now_ms();
        let meta = RuntimeMeta {
            protocol_version: PROTOCOL_VERSION,
            schema_version,
            runtime_version: env!("CARGO_PKG_VERSION").to_string(),
            runtime_id: runtime_id.clone(),
            pid: std::process::id(),
            started_at_ms,
            endpoint: endpoint.as_str(),
            auth_token_file: "auth.token".into(),
        };
        write_runtime_meta(&root, &meta)?;

        // 8. Engine thread (single Store writer).
        let shared = Arc::new(SharedState::new(
            runtime_id.clone(),
            env!("CARGO_PKG_VERSION").to_string(),
            schema_version,
            started_at_ms,
            Instant::now(),
            std::process::id(),
        ));
        // Persist the runtime-wide scheduling capacity so collab transactions see it.
        store
            .meta_set(
                "global_max_concurrency",
                &opts.config.global_max_concurrency.to_string(),
            )
            .map_err(|e| ServerError::Store(format!("persist concurrency limit failed: {e}")))?;
        // 039 local resource ledger: seed the CPU/RAM/GPU quota keys on first
        // start (ensure-style; an admin-set quota via resource.setQuota wins on
        // later restarts). Unlimited (0) means the ledger never blocks a
        // dispatch, so existing deployments keep their behavior.
        for (key, default) in [
            ("local_cpu_quota", "0"),
            ("local_memory_mb_quota", "0"),
            ("local_gpu_quota", "0"),
        ] {
            if store.meta_get(key)?.is_none() {
                store
                    .meta_set(key, default)
                    .map_err(|e| ServerError::Store(format!("persist {key} failed: {e}")))?;
            }
        }
        store
            .meta_set(
                "max_recursion_depth",
                &opts.config.max_recursion_depth.to_string(),
            )
            .map_err(|e| ServerError::Store(format!("persist recursion depth failed: {e}")))?;
        store
            .meta_set(
                "stall_timeout_ms",
                &opts.config.stall_timeout_ms.to_string(),
            )
            .map_err(|e| ServerError::Store(format!("persist stall timeout failed: {e}")))?;
        store
            .meta_set(
                "proactive_message_budget",
                &opts.config.proactive_message_budget.to_string(),
            )
            .map_err(|e| ServerError::Store(format!("persist proactive budget failed: {e}")))?;
        store
            .meta_set(
                "proactive_reasoning_budget_cny",
                &opts.config.proactive_reasoning_budget_cny.to_string(),
            )
            .map_err(|e| ServerError::Store(format!("persist proactive reasoning budget failed: {e}")))?;
        let subscription_limits = opts.subscription_limits;
        let engine = Engine::start(
            root.clone(),
            store,
            shared,
            signal.clone(),
            log.clone(),
            opts.config.shutdown_grace_ms,
            subscription_limits,
            opts.config.backup_keep,
            opts.config.risk_policy.clone(),
            opts.config.model_proxy.clone(),
            opts.config.max_frame_bytes,
            opts.config.upgrade_auto_adopt,
            opts.config.upgrade_binary.clone(),
            opts.upgrade_check_interval.unwrap_or_else(|| {
                Duration::from_secs(opts.config.upgrade_check_seconds)
            }),
        )?;
        crate::upgrade::complete_boot(&root, env!("CARGO_PKG_VERSION"), now_ms())
            .map_err(|e| ServerError::Upgrade(e.to_string()))?;
        if let Ok(backups) = list_backups(&root) {
            if let Some(latest) = backups
                .iter()
                .filter(|b| b.state == BackupState::Complete)
                .max_by_key(|b| b.created_at_ms)
            {
                engine.shared().set_last_backup(Some(
                    crate::engine::LastBackupInfo {
                        id: latest.id.clone(),
                        at_ms: latest.created_at_ms,
                        ok: latest.verified_at_ms.is_some(),
                    },
                ));
            }
        }

        log.info(
            "runtime.start",
            json!({
                "runtimeId": runtime_id,
                "runtimeVersion": env!("CARGO_PKG_VERSION"),
                "schemaVersion": schema_version,
                "protocolVersion": PROTOCOL_VERSION,
                "pid": std::process::id(),
                "endpoint": endpoint.as_str(),
            }),
        );

        // 9. Supervisor and its Engine-backed journal.
        let journal = Arc::new(engine.process_journal());
        let supervisor = Arc::new(
            Supervisor::new(journal).map_err(|e| ServerError::Internal(e.to_string()))?,
        );
        engine.set_supervisor(supervisor.clone());

        // 10. Idle maintenance thread.
        let idle_join = spawn_idle_thread(
            &opts,
            engine.shared().clone(),
            signal.clone(),
            log.clone(),
            supervisor.clone(),
        );
        // 11. Automatic backup scheduler.
        let backup_join = spawn_backup_thread(&opts, engine.clone(), signal.clone(), log.clone());
        // 12. Optional local command-center dashboard (127.0.0.1 only).
        let dashboard_join = if opts.config.dashboard_port != 0 {
            Some(
                crate::dashboard::start(
                    &root,
                    &token,
                    opts.config.dashboard_port,
                    engine.clone(),
                    signal.clone(),
                    log.clone(),
                )
                .map_err(|e| ServerError::Bind(format!("dashboard bind failed: {e}")))?,
            )
        } else {
            None
        };
        // 13. Lease expiry sweep thread (worker crash/retry recovery).
        let sweep_join = spawn_lease_sweeper(engine.clone(), signal.clone());
        Ok((
            listener,
            engine,
            supervisor,
            idle_join,
            backup_join,
            dashboard_join,
            sweep_join,
            token,
        ))
    })();

    let (listener, engine, supervisor, idle_join, backup_join, dashboard_join, sweep_join, token) =
        match startup {
            Ok(started) => started,
            Err(error) => {
                // CleanupGuard drops here and removes metadata/socket; the lock is
                // released when `lock` drops after the guard.
                notify_error(&ready, &error);
                return Err(error);
            }
        };

    let server_state = Arc::new(ServerState::new(
        engine.clone(),
        token,
        opts.config.max_connections,
        opts.config.max_frame_bytes,
        Duration::from_millis(opts.config.handshake_timeout_ms),
        log.clone(),
    ));

    if let Some(tx) = &ready {
        let _ = tx.send(Ok((engine.clone(), supervisor.clone())));
    }

    // 10. Accept loop until a shutdown request (RPC, idle, or process signal).
    loop {
        if !signal.is_requested() && external_signal() {
            engine.shared().start_draining();
            log.info("runtime.signal", json!({}));
            signal.request(None, 0);
        }
        if signal.is_requested() {
            break;
        }
        match listener.accept() {
            Ok(Some(stream)) => {
                if signal.is_requested() || external_signal() {
                    // Shutdown raced with accept: drop the stream and let the
                    // loop observe the signal on its next iteration.
                    drop(stream);
                } else {
                    match server::try_admit(&server_state) {
                        Some(id) => server::spawn_connection(&server_state, id, stream),
                        None => server::reject_busy(&server_state, stream),
                    }
                }
            }
            Ok(None) => {}
            Err(error) => {
                log.warn(
                    "runtime.accept_error",
                    json!({ "error": error.to_string() }),
                );
                std::thread::sleep(ACCEPT_ERROR_BACKOFF);
            }
        }
    }

    // 11. Graceful drain.
    let shared = engine.shared().clone();
    shared.start_draining();
    let grace_ms = signal
        .grace_ms()
        .unwrap_or(opts.config.shutdown_grace_ms)
        .min(MAX_SHUTDOWN_GRACE_MS);
    let drain_started = Instant::now();
    let deadline = drain_started
        .checked_add(Duration::from_millis(grace_ms))
        .unwrap_or_else(|| drain_started + Duration::from_millis(MAX_SHUTDOWN_GRACE_MS));
    log.info("runtime.draining", json!({ "graceMs": grace_ms }));

    // Stop accepting and release the listening socket/pipe so new probes fail
    // fast. runtime.json stays until the very end, while the lock is held.
    drop(listener);

    // Wait for in-flight requests (including requests queued for the Engine)
    // and backup jobs up to grace. The wait closes request admission before it
    // returns, so every accepted request completes (or the grace expires).
    if !shared.wait_requests_drained(deadline) {
        log.warn(
            "runtime.drain_timeout",
            json!({ "activeRequests": shared.active_requests.load(Ordering::SeqCst) }),
        );
        // Cancel in-flight backup jobs and give workers a bounded moment to
        // notice the cancellation and clean their temporary directories.
        engine.cancel_backup_jobs();
        let cancel_deadline = Instant::now() + Duration::from_millis(500);
        while shared.active_backups.load(Ordering::SeqCst) > 0 && Instant::now() < cancel_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    // Notify subscribed clients that their streams end before closing
    // connections. Pumps flush `stream_closed { reason: "shutdown" }` through
    // their connection writer threads; give them a bounded slice of the
    // remaining grace to finish.
    let closed_subscriptions = engine.close_subscriptions("shutdown");
    if closed_subscriptions > 0 {
        let now = Instant::now();
        let flush_deadline = now
            .checked_add(Duration::from_millis(500))
            .unwrap_or(now)
            .min(deadline.max(now));
        while shared.pending_stream_closes.load(Ordering::SeqCst) > 0
            && Instant::now() < flush_deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // Flush queued responses, then close all live connections and wait for
    // their reader threads to unregister.
    server_state.close_all_connections_gracefully(CONNECTION_CLOSE_WAIT);
    let close_deadline = Instant::now()
        .checked_add(CONNECTION_CLOSE_WAIT)
        .unwrap_or_else(Instant::now);
    if !server_state.wait_connections_closed(close_deadline) {
        log.warn(
            "runtime.connections_close_timeout",
            json!({ "remaining": server_state.active_connections() }),
        );
    }

    // Terminate any supervised process trees before closing the store so the
    // final process.stopped/process.failed journal events are still committed.
    if let Err(error) = supervisor.stop_all(deadline.saturating_duration_since(Instant::now())) {
        log.warn(
            "runtime.supervisor_stop_failed",
            json!({ "error": error.to_string() }),
        );
    }

    // Stop the engine: WAL checkpoint (TRUNCATE), close the Store, join.
    if let Err(error) = engine.shutdown() {
        log.warn("runtime.engine_shutdown_failed", json!({ "error": error }));
    }
    let _ = idle_join.join();
    if let Some(backup_join) = backup_join {
        let _ = backup_join.join();
    }
    if let Some(dashboard_join) = dashboard_join {
        let _ = dashboard_join.join();
    }
    let _ = sweep_join.join();

    // Cleanup metadata and socket BEFORE releasing the lock, then fsync root.
    guard.cleanup();
    #[cfg(unix)]
    if let Ok(dir) = File::open(root.path()) {
        let _ = dir.sync_all();
    }

    let outcome = ShutdownOutcome {
        exit_code: signal.exit_code(),
    };
    log.info("runtime.stopped", json!({ "exitCode": outcome.exit_code }));

    if let Some(tx) = &opts.exit_code_channel {
        let _ = tx.send(outcome.exit_code);
    }
    // Drop order: guard (disarmed), then `lock` releases the runtime lock.
    drop(lock);
    Ok(outcome)
}

fn spawn_lease_sweeper(engine: EngineHandle, signal: Arc<ShutdownSignal>) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("swarm-lease-sweep".into())
        .spawn(move || loop {
            if signal.is_requested() || external_signal() {
                break;
            }
            engine.sweep_expired_leases();
            engine.process_integration_queue();
            engine.schedule_fair_share();
            engine.archive_completed_swarms();
            engine.advance_upgrade_drain();
            engine.maybe_auto_adopt_upgrade();
            std::thread::sleep(Duration::from_millis(200));
        })
        .expect("spawn lease sweeper")
}

fn spawn_backup_thread(
    opts: &ServerOptions,
    engine: EngineHandle,
    signal: Arc<ShutdownSignal>,
    log: RuntimeLog,
) -> Option<JoinHandle<()>> {
    let interval = opts.auto_backup_interval.or_else(|| {
        if opts.config.backup_every_minutes == 0 {
            None
        } else {
            Some(Duration::from_secs(
                opts.config.backup_every_minutes.saturating_mul(60),
            ))
        }
    })?;
    if interval.is_zero() {
        return None;
    }
    std::thread::Builder::new()
        .name("swarm-backup-sched".into())
        .spawn(move || {
            let mut next = Instant::now() + interval;
            loop {
                if signal.is_requested() || external_signal() {
                    break;
                }
                if Instant::now() >= next {
                    engine.trigger_auto_backup();
                    next = Instant::now() + interval;
                }
                let sleep_for = Duration::from_millis(20).min(interval);
                std::thread::sleep(sleep_for);
            }
            log.debug("backup.scheduler_stopped", json!({}));
        })
        .ok()
}

fn spawn_idle_thread(
    opts: &ServerOptions,
    shared: Arc<SharedState>,
    signal: Arc<ShutdownSignal>,
    log: RuntimeLog,
    supervisor: Arc<Supervisor>,
) -> JoinHandle<()> {
    let idle_seconds = opts.config.idle_exit_seconds;
    let idle_gate = opts.idle_gate.clone();
    std::thread::Builder::new()
        .name("swarm-idle".into())
        .spawn(move || {
            if idle_seconds == 0 {
                return;
            }
            let mut tracker = IdleTracker::new(idle_seconds);
            loop {
                if signal.is_requested() || external_signal() {
                    break;
                }
                let gate_idle = idle_gate.as_ref().map(|g| g.is_idle()).unwrap_or(true);
                let busy = shared.active_mutations.load(Ordering::SeqCst) > 0
                    || shared.active_subscriptions.load(Ordering::SeqCst) > 0
                    || shared.active_backups.load(Ordering::SeqCst) > 0
                    || shared.active_processes.load(Ordering::SeqCst) > 0
                    || supervisor.active_count() > 0;
                let idle = gate_idle && !busy;
                let now = now_ms();
                tracker.set_idle(idle, now);
                if tracker.should_exit(now) {
                    log.info(
                        "runtime.idle_exit",
                        json!({ "idleExitSeconds": idle_seconds }),
                    );
                    shared.start_draining();
                    signal.request(Some(0), 0);
                    break;
                }
                std::thread::sleep(IDLE_TICK);
            }
        })
        .expect("spawn idle thread")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_v4_validation() {
        assert!(is_uuid_v4(&uuid_v4()));
        assert!(!is_uuid_v4("not-a-uuid"));
        assert!(!is_uuid_v4("12345678-1234-1234-1234-123456789012"));
    }

    #[test]
    fn token_validation() {
        assert!(is_valid_token(&"a".repeat(64)));
        assert!(!is_valid_token(&"a".repeat(63)));
        assert!(!is_valid_token(&"g".repeat(64)));
    }
}
