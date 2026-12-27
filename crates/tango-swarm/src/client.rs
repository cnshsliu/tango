//! Local client for the Swarm runtime: handshake, sequential RPC, and
//! connect-or-start.

use std::io::BufReader;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::config::SwarmConfig;
use crate::ipc::{self, PlatformStream, TransportError};
use crate::lifecycle::{LockError, RootLock};
use crate::paths::{Endpoint, SwarmRoot};
use crate::protocol::{
    read_frame, write_frame, ClientInfo, ErrorCode, EventFrame, Frame, Hello, HelloAck, ReadError,
    Request, RpcError, StreamClosed, PROTOCOL_VERSION,
};

/// Largest frame a client will accept or send (matches the maxFrameBytes cap).
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Short connect attempt for `Client::connect_local` so probes and commands
/// fail fast when no runtime is listening.
const LOCAL_CONNECT_TIMEOUT: Duration = Duration::from_millis(150);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const START_TIMEOUT: Duration = Duration::from_secs(10);
const PROBE_CONNECT_TIMEOUT: Duration = Duration::from_millis(150);
const PROBE_HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(500);
/// How long connect-or-start retries the initial probe before taking the start
/// lock (spec §3.3 step 2).
const PROBE_RETRY_WINDOW: Duration = Duration::from_millis(500);
const START_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// Bound on how many detached children connect-or-start will launch in one
/// call (e.g. one exiting with AlreadyRunning while the previous runtime
/// finishes draining).
const MAX_START_SPAWN_ATTEMPTS: u32 = 3;

#[derive(Debug, Clone, PartialEq)]
pub enum ClientError {
    Io(String),
    Timeout,
    Rpc(RpcError),
    NotRunning,
    StartFailed(String),
    UnsupportedProtocol(RpcError),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Io(m) => write!(f, "client i/o error: {m}"),
            ClientError::Timeout => f.write_str("runtime request timed out"),
            ClientError::Rpc(e) => write!(f, "{e}"),
            ClientError::NotRunning => f.write_str("runtime is not running"),
            ClientError::StartFailed(m) => write!(f, "failed to start runtime: {m}"),
            ClientError::UnsupportedProtocol(e) => write!(f, "unsupported protocol: {e}"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<RpcError> for ClientError {
    fn from(error: RpcError) -> Self {
        ClientError::Rpc(error)
    }
}

fn rpc_from_error_frame(frame: crate::protocol::ErrorFrame) -> RpcError {
    RpcError {
        code: frame.code,
        message: frame.message,
        details: frame.details,
    }
}

fn transport_error_to_client(error: TransportError) -> ClientError {
    match error {
        TransportError::Unsupported(m) => ClientError::Io(m),
        TransportError::Io(e) => ClientError::Io(e.to_string()),
    }
}

/// True for connection failures that mean "no runtime is listening".
fn connect_error_is_not_running(error: &TransportError) -> bool {
    match error {
        TransportError::Unsupported(_) => false,
        TransportError::Io(e) => matches!(
            e.kind(),
            std::io::ErrorKind::NotFound
                | std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::TimedOut
        ),
    }
}

fn io_to_client(error: std::io::Error) -> ClientError {
    if ipc::is_timeout_error(&error) {
        ClientError::Timeout
    } else {
        ClientError::Io(error.to_string())
    }
}

/// Items yielded by an event subscription stream.
#[derive(Debug)]
pub enum StreamItem {
    Event(EventFrame),
    Closed(StreamClosed),
    Timeout,
    EndOfStream,
}

/// An independent event subscription connection. Created with
/// [`Client::subscribe`]; the control client that created it stays usable for
/// requests.
pub struct EventStream {
    reader: BufReader<PlatformStream>,
    subscription_id: String,
    replay_through_seq: u64,
    last_seq: u64,
}

impl std::fmt::Debug for EventStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventStream")
            .field("subscriptionId", &self.subscription_id)
            .field("replayThroughSeq", &self.replay_through_seq)
            .field("lastSeq", &self.last_seq)
            .finish_non_exhaustive()
    }
}

impl EventStream {
    /// Waits up to `timeout` for the next item on this subscription.
    pub fn next(&mut self, timeout: Duration) -> Result<StreamItem, ClientError> {
        // On macOS `setsockopt(SO_RCVTIMEO)` returns EINVAL once the peer has
        // fully closed the socket, even when already-received frames are still
        // buffered locally. Treat the timeout update as best effort and let the
        // read itself surface EOF or a real error.
        let _ = self.reader.get_ref().set_read_timeout(Some(timeout));
        loop {
            match read_frame(&mut self.reader, MAX_FRAME_BYTES) {
                Ok(Some(Frame::Event(event))) => {
                    if event.subscription_id != self.subscription_id {
                        continue;
                    }
                    self.last_seq = event.seq;
                    return Ok(StreamItem::Event(event));
                }
                Ok(Some(Frame::StreamClosed(closed))) => {
                    if closed.subscription_id != self.subscription_id {
                        continue;
                    }
                    return Ok(StreamItem::Closed(closed));
                }
                Ok(Some(Frame::Error(error))) => {
                    return Err(ClientError::Rpc(rpc_from_error_frame(error)));
                }
                Ok(Some(_)) => continue,
                Ok(None) => return Ok(StreamItem::EndOfStream),
                Err(ReadError::Io(error)) => {
                    if ipc::is_timeout_error(&error) {
                        return Ok(StreamItem::Timeout);
                    }
                    return Err(ClientError::Io(error.to_string()));
                }
                Err(ReadError::Oversize) => {
                    return Err(ClientError::Io(
                        "event frame exceeds maximum size".to_string(),
                    ));
                }
                Err(ReadError::InvalidFrame(error)) => return Err(ClientError::Rpc(error)),
            }
        }
    }

    pub fn subscription_id(&self) -> &str {
        &self.subscription_id
    }

    pub fn replay_through_seq(&self) -> u64 {
        self.replay_through_seq
    }

    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }
}

pub struct Client {
    endpoint: Endpoint,
    token: String,
    hello_ack: HelloAck,
    stream: Mutex<BufReader<PlatformStream>>,
    next_id: AtomicU64,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("endpoint", &self.endpoint.as_str())
            .field("runtimeId", &self.hello_ack.runtime_id)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Connects to a runtime endpoint and completes the hello handshake.
    pub fn connect(endpoint: &Endpoint, token: &str) -> Result<Self, ClientError> {
        connect_inner(endpoint, token, CONNECT_TIMEOUT, HANDSHAKE_TIMEOUT)
    }

    /// Connects to the runtime for `root` using `<root>/auth.token`.
    ///
    /// The connect attempt is short so callers probing a stopped runtime fail
    /// fast; connect-or-start retries this with its own bounded window.
    pub fn connect_local(root: &SwarmRoot) -> Result<Self, ClientError> {
        connect_local_inner(root, LOCAL_CONNECT_TIMEOUT, HANDSHAKE_TIMEOUT)
    }

    pub fn endpoint(&self) -> Endpoint {
        self.endpoint.clone()
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn hello_ack(&self) -> &HelloAck {
        &self.hello_ack
    }

    /// Sends one request and waits for the matching response. Event frames
    /// arriving on the connection are skipped.
    pub fn request(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.request_with_timeout(method, params, REQUEST_TIMEOUT)
    }

    pub fn request_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, RpcError> {
        self.request_raw(method, params, timeout)
            .map_err(|error| match error {
            ClientError::Rpc(rpc) => rpc,
            other => RpcError::new(ErrorCode::Internal, other.to_string()),
        })
    }

    /// Opens an independent authenticated connection with the stored endpoint
    /// and token, starts an `events.subscribe` request there, and returns the
    /// resulting event stream. The original client remains usable.
    pub fn subscribe(
        &self,
        after_seq: Option<u64>,
        kinds: Option<&[String]>,
    ) -> Result<EventStream, ClientError> {
        let client = Client::connect(&self.endpoint, &self.token)?;
        let mut params = serde_json::Map::new();
        if let Some(after) = after_seq {
            params.insert("afterSeq".into(), serde_json::json!(after));
        }
        if let Some(kinds) = kinds {
            params.insert("kinds".into(), serde_json::json!(kinds));
        }
        let result =
            client.request_raw("events.subscribe", Value::Object(params), REQUEST_TIMEOUT)?;
        let object = result
            .as_object()
            .ok_or_else(|| ClientError::Io("malformed subscribe response".to_string()))?;
        let subscription_id = object
            .get("subscriptionId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| ClientError::Io("malformed subscribe response".to_string()))?
            .to_string();
        let replay_through_seq = object
            .get("replayThroughSeq")
            .and_then(Value::as_u64)
            .ok_or_else(|| ClientError::Io("malformed subscribe response".to_string()))?;
        let reader = client
            .stream
            .into_inner()
            .unwrap_or_else(|p| p.into_inner());
        Ok(EventStream {
            reader,
            subscription_id,
            replay_through_seq,
            last_seq: 0,
        })
    }

    fn request_raw(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, ClientError> {
        let mut guard = self.stream.lock().unwrap_or_else(|p| p.into_inner());
        let request_id = format!("c-{}", self.next_id.fetch_add(1, Ordering::SeqCst) + 1);
        if let Err(error) = guard.get_ref().set_read_timeout(Some(timeout)) {
            return Err(io_to_client(error));
        }
        let frame = Frame::Request(Request {
            id: request_id.clone(),
            method: method.to_string(),
            params,
        });
        write_frame(guard.get_mut(), &frame, MAX_FRAME_BYTES)
            .map_err(|e| ClientError::Io(e.to_string()))?;
        loop {
            match read_frame(&mut *guard, MAX_FRAME_BYTES) {
                Ok(Some(Frame::Response(response))) if response.id == request_id => {
                    if response.ok {
                        return Ok(response.result.unwrap_or(Value::Null));
                    }
                    return Err(ClientError::Rpc(response.error.unwrap_or_else(|| {
                        RpcError::new(ErrorCode::Internal, "malformed error response")
                    })));
                }
                Ok(Some(Frame::Response(_))) => continue,
                Ok(Some(Frame::Event(_))) => continue,
                Ok(Some(Frame::StreamClosed(_))) => continue,
                Ok(Some(Frame::Error(error))) => {
                    return Err(ClientError::Rpc(rpc_from_error_frame(error)));
                }
                Ok(Some(_)) => {
                    return Err(ClientError::Io("unexpected frame from runtime".to_string()));
                }
                Ok(None) => {
                    return Err(ClientError::Io("runtime closed the connection".to_string()));
                }
                Err(ReadError::Io(error)) => return Err(io_to_client(error)),
                Err(ReadError::Oversize) => {
                    return Err(ClientError::Io(
                        "response frame exceeds maximum size".to_string(),
                    ));
                }
                Err(ReadError::InvalidFrame(error)) => return Err(ClientError::Rpc(error)),
            }
        }
    }
}

fn connect_inner(
    endpoint: &Endpoint,
    token: &str,
    connect_timeout: Duration,
    handshake_timeout: Duration,
) -> Result<Client, ClientError> {
    let stream = ipc::connect(endpoint, connect_timeout).map_err(transport_error_to_client)?;
    handshake_stream(stream, endpoint, token, handshake_timeout)
}

fn handshake_stream(
    mut stream: PlatformStream,
    endpoint: &Endpoint,
    token: &str,
    handshake_timeout: Duration,
) -> Result<Client, ClientError> {
    let _ = stream.set_write_timeout(Some(ipc::DEFAULT_WRITE_TIMEOUT));
    let _ = stream.set_read_timeout(Some(handshake_timeout));
    let hello = Frame::Hello(Hello {
        protocol_version: PROTOCOL_VERSION,
        token: token.to_string(),
        client: ClientInfo {
            name: "tango-swarm-client".into(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            pid: std::process::id(),
        },
    });
    write_frame(&mut stream, &hello, MAX_FRAME_BYTES).map_err(|e| match e {
        crate::protocol::WriteError::Io(io) => io_to_client(io),
        other => ClientError::Io(other.to_string()),
    })?;

    let mut reader = BufReader::new(stream);
    let frame = match read_frame(&mut reader, MAX_FRAME_BYTES) {
        Ok(Some(frame)) => frame,
        Ok(None) => {
            return Err(ClientError::Io(
                "runtime closed the connection during handshake".to_string(),
            ))
        }
        Err(ReadError::Io(error)) => return Err(io_to_client(error)),
        Err(ReadError::Oversize) => {
            return Err(ClientError::Io(
                "handshake frame exceeds maximum size".to_string(),
            ))
        }
        Err(ReadError::InvalidFrame(error)) => return Err(ClientError::Rpc(error)),
    };
    let ack = match frame {
        Frame::HelloAck(ack) => ack,
        Frame::Error(error) => {
            let rpc = rpc_from_error_frame(error);
            if rpc.code == ErrorCode::UnsupportedProtocol {
                return Err(ClientError::UnsupportedProtocol(rpc));
            }
            return Err(ClientError::Rpc(rpc));
        }
        other => {
            // Never echo a token; this is only the frame type name.
            let kind = match other {
                Frame::Hello(_) => "hello",
                Frame::Request(_) => "request",
                Frame::Response(_) => "response",
                Frame::Cancel(_) => "cancel",
                Frame::Event(_) => "event",
                Frame::Ping => "ping",
                Frame::Pong => "pong",
                Frame::StreamClosed(_) => "stream_closed",
                Frame::HelloAck(_) => "hello_ack",
                Frame::Error(_) => "error",
            };
            return Err(ClientError::Io(format!(
                "unexpected handshake frame from runtime: {kind}"
            )));
        }
    };
    if let Err(error) = crate::protocol::negotiate_version(ack.protocol_version) {
        return Err(ClientError::UnsupportedProtocol(error));
    }
    if let Err(error) = reader.get_ref().set_read_timeout(Some(REQUEST_TIMEOUT)) {
        return Err(io_to_client(error));
    }
    Ok(Client {
        endpoint: endpoint.clone(),
        token: token.to_string(),
        hello_ack: ack,
        stream: Mutex::new(reader),
        next_id: AtomicU64::new(0),
    })
}

fn read_local_token(root: &SwarmRoot) -> Result<String, ClientError> {
    match std::fs::read_to_string(root.auth_token()) {
        Ok(text) => Ok(text.trim().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(ClientError::NotRunning),
        Err(e) => Err(ClientError::Io(format!("failed to read auth.token: {e}"))),
    }
}

fn connect_local_inner(
    root: &SwarmRoot,
    connect_timeout: Duration,
    handshake_timeout: Duration,
) -> Result<Client, ClientError> {
    let token = read_local_token(root)?;
    let endpoint = root.endpoint();
    let stream = match ipc::connect(&endpoint, connect_timeout) {
        Ok(stream) => stream,
        Err(error) if connect_error_is_not_running(&error) => return Err(ClientError::NotRunning),
        Err(error) => return Err(transport_error_to_client(error)),
    };
    handshake_stream(stream, &endpoint, &token, handshake_timeout)
}

/// Best-effort fast probe used by connect-or-start.
fn probe_local(root: &SwarmRoot) -> Option<Client> {
    match connect_local_inner(root, PROBE_CONNECT_TIMEOUT, PROBE_HANDSHAKE_TIMEOUT) {
        Ok(client) => Some(client),
        Err(_) => None,
    }
}

/// Retries the probe for at most `window` before connect-or-start takes the
/// start lock, covering a runtime that is just starting or just exiting.
fn probe_local_retrying(root: &SwarmRoot, window: Duration) -> Option<Client> {
    let deadline = Instant::now() + window;
    loop {
        if let Some(client) = probe_local(root) {
            return Some(client);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(START_POLL_INTERVAL);
    }
}

/// Connects to an existing runtime for `root`, or starts one with the current
/// executable.
pub fn ensure_runtime(root: &SwarmRoot, config: &SwarmConfig) -> Result<Client, ClientError> {
    let exe = std::env::current_exe()
        .map_err(|e| ClientError::StartFailed(format!("cannot locate current executable: {e}")))?;
    ensure_runtime_with_binary(root, config, None, &exe)
}

/// Connects to an existing runtime for `root`, or spawns `binary serve --root
/// <root>` detached while holding `start.lock`, waits up to 10 s for it to
/// become ready, then releases the start lock.
///
/// `config` is the caller's already-loaded configuration; the spawned child
/// loads its own configuration from `home` (via `TANGO_HOME`) because the
/// runtime CLI has no config-file flag.
pub fn ensure_runtime_with_binary(
    root: &SwarmRoot,
    config: &SwarmConfig,
    home: Option<&Path>,
    binary: &Path,
) -> Result<Client, ClientError> {
    let _ = config;
    let log_path = root.path().join("logs").join("runtime.log");
    let deadline = Instant::now() + START_TIMEOUT;

    // Spec §3.3 steps 1-2: retry the probe briefly (~500 ms) on connect or
    // handshake failure before taking start.lock.
    if let Some(client) = probe_local_retrying(root, PROBE_RETRY_WINDOW) {
        return Ok(client);
    }

    // Serialize starters on start.lock. While another starter holds it, wait
    // for it to succeed (connect works) or for the lock to become free.
    let start_lock = loop {
        match RootLock::acquire_start(root) {
            Ok(lock) => break lock,
            Err(LockError::Held) => {
                if let Some(client) = probe_local(root) {
                    return Ok(client);
                }
                if Instant::now() >= deadline {
                    return Err(ClientError::StartFailed(format!(
                        "timed out waiting for another runtime starter; see {}",
                        log_path.display()
                    )));
                }
                std::thread::sleep(START_POLL_INTERVAL);
            }
            Err(LockError::Io(e)) => {
                return Err(ClientError::StartFailed(format!(
                    "cannot acquire start lock: {e}"
                )));
            }
        }
    };

    // Re-check after acquiring the lock: the previous holder may have started
    // the runtime just before releasing it.
    if let Some(client) = probe_local_retrying(root, PROBE_RETRY_WINDOW) {
        drop(start_lock);
        return Ok(client);
    }

    let start_deadline = Instant::now() + START_TIMEOUT;
    let mut child: Option<Child> = None;
    let mut last_exit: Option<std::process::ExitStatus> = None;
    let mut spawn_attempts = 0u32;
    loop {
        if let Some(client) = probe_local(root) {
            drop(start_lock);
            if let Some(child) = child.take() {
                reap_detached(child);
            }
            return Ok(client);
        }
        if Instant::now() >= start_deadline {
            if let Some(mut child) = child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let detail = match last_exit {
                Some(status) => format!("runtime exited during startup ({status})"),
                None => format!(
                    "timed out after {}s waiting for runtime to become ready",
                    START_TIMEOUT.as_secs()
                ),
            };
            return Err(ClientError::StartFailed(format!(
                "{detail}; see {}",
                log_path.display()
            )));
        }
        if child.is_none() {
            if spawn_attempts >= MAX_START_SPAWN_ATTEMPTS {
                let detail = match last_exit {
                    Some(status) => format!("runtime exited during startup ({status})"),
                    None => "runtime failed to start".to_string(),
                };
                return Err(ClientError::StartFailed(format!(
                    "{detail}; see {}",
                    log_path.display()
                )));
            }
            // Only spawn once the single-instance lock is free: a child that
            // starts while another runtime (e.g. one draining) holds the lock
            // would exit with AlreadyRunning, so wait for it to finish instead.
            match RootLock::acquire(root) {
                Ok(lock) => drop(lock),
                Err(LockError::Held) => {
                    std::thread::sleep(START_POLL_INTERVAL);
                    continue;
                }
                Err(LockError::Io(e)) => {
                    return Err(ClientError::StartFailed(format!(
                        "cannot inspect runtime lock: {e}; see {}",
                        log_path.display()
                    )));
                }
            }
            spawn_attempts += 1;
            child = Some(spawn_runtime_process(binary, root, home, &log_path)?);
        }
        let current = child.as_mut().expect("child was just spawned");
        match current.try_wait() {
            Ok(Some(status)) => {
                last_exit = Some(status);
                child = None;
            }
            Ok(None) => std::thread::sleep(START_POLL_INTERVAL),
            Err(e) => {
                return Err(ClientError::StartFailed(format!(
                    "failed to check runtime process: {e}; see {}",
                    log_path.display()
                )));
            }
        }
    }
}

fn spawn_runtime_process(
    binary: &Path,
    root: &SwarmRoot,
    home: Option<&Path>,
    log_path: &Path,
) -> Result<Child, ClientError> {
    let mut cmd = Command::new(binary);
    cmd.arg("serve").arg("--root").arg(root.path());
    if let Some(home) = home {
        cmd.env("TANGO_HOME", home);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    let spawned = {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        cmd.spawn()
    };
    #[cfg(windows)]
    let spawned = {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: detached, hidden console.
        cmd.creation_flags(0x0800_0000);
        // A CLI started with piped stdio has inheritable pipe handles as its
        // own std handles. `CreateProcessW` otherwise lets the long-lived
        // runtime inherit them, keeping the caller's pipes open until the
        // runtime exits (for `Command::output()` that is a hang). Clear the
        // inherit bit only around this spawn and restore it afterwards.
        let _lock = STDIO_INHERIT_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let saved = clear_stdio_inheritance().map_err(|error| {
            ClientError::StartFailed(format!(
                "cannot isolate runtime stdio handles: {error}; see {}",
                log_path.display()
            ))
        })?;
        let result = cmd.spawn();
        restore_stdio_inheritance(&saved);
        result
    };
    #[cfg(not(any(unix, windows)))]
    let spawned = cmd.spawn();
    spawned.map_err(|e| {
        ClientError::StartFailed(format!(
            "failed to spawn {}: {e}; see {}",
            binary.display(),
            log_path.display()
        ))
    })
}

#[cfg(windows)]
static STDIO_INHERIT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(windows)]
struct InheritedStdHandle {
    handle: windows_sys::Win32::Foundation::HANDLE,
    flags: u32,
}

#[cfg(windows)]
fn clear_stdio_inheritance() -> std::io::Result<Vec<InheritedStdHandle>> {
    use windows_sys::Win32::Foundation::{
        GetHandleInformation, SetHandleInformation, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    let mut saved = Vec::new();
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        let handle = unsafe { GetStdHandle(id) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        let mut flags = 0u32;
        if unsafe { GetHandleInformation(handle, &mut flags) } == 0 {
            continue;
        }
        if flags & HANDLE_FLAG_INHERIT != 0 {
            if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
                let error = std::io::Error::last_os_error();
                restore_stdio_inheritance(&saved);
                return Err(error);
            }
            saved.push(InheritedStdHandle { handle, flags });
        }
    }
    Ok(saved)
}

#[cfg(windows)]
fn restore_stdio_inheritance(saved: &[InheritedStdHandle]) {
    use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
    for item in saved {
        let flags = item.flags & HANDLE_FLAG_INHERIT;
        unsafe {
            SetHandleInformation(item.handle, HANDLE_FLAG_INHERIT, flags);
        }
    }
}

/// Reaps a detached runtime process on a background thread so it never becomes
/// a zombie after the caller has disconnected and the runtime exits.
fn reap_detached(child: Child) {
    let _ = std::thread::Builder::new()
        .name("swarm-reap".into())
        .spawn(move || {
            let mut child = child;
            let _ = child.wait();
        });
}
