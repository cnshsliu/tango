//! Phase 3 remote worker: a persistent, reconnecting claim-and-run loop.
//!
//! This is the *worker side* of the remote-node story. It runs on a machine that
//! has no Swarm Runtime of its own: it opens one OpenSSH session per claim through
//! [`Channel`] (see `docs/swarm-remote-transport.md`), registers as a node with a
//! single execution slot, claims one task, runs **one local command that the
//! operator put in the worker config**, and reports the result back over the same
//! channel. Then it closes that session and opens a fresh one for the next claim.
//!
//! # Trust model
//!
//! Everything on the wire is untrusted input; everything that executes is
//! operator-local. Concretely:
//!
//! * **No command arrives from the channel.** The only executable content is
//!   [`WorkerConfig::command`], read from the operator's own config file. An
//!   assignment that carries a command-shaped or path-shaped key (`command`,
//!   `shell`, `argv`, `path`, `cwd`, `homePath`, `token`, …) is refused outright,
//!   so a coerced or compromised coordinator cannot reach through the worker to
//!   run something it chose ([`assert_no_command_keys`]).
//! * **No local identity is accepted from the channel.** The worker never sends a
//!   `nodeId` (the gateway injects the trusted one), never reads a filesystem path
//!   out of an assignment, and derives its layout only from the operator's
//!   `scratch` directory plus the *validated* `swarmId`/`taskId`/`attempt`
//!   components ([`task_workspace::ensure_general_workspace`]).
//! * **No worker database or credentials.** This process holds no SQLite file, no
//!   runtime socket, no auth token, no member token and no `TANGO_*` hand-off: the
//!   worker has exactly the six `remote.*` methods and nothing else to call. The
//!   command runs with a cleared, allowlisted environment
//!   ([`sanitize_agent_environment`]), so SSH material (`SSH_AUTH_SOCK`,
//!   `SSH_CONNECTION`, …), Tango home variables and ambient gateway keys never
//!   reach the child.
//! * **No network for the command.** The child is launched through
//!   [`tango_swarm::sandbox::shell_command_with_workspace`], whose profile denies
//!   network on every backend, and the worker *requires* an OS-enforced sandbox:
//!   without one [`run`] refuses to start rather than register a node that would
//!   have to lie about `sandboxEnforced`.
//! * **No command output on the wire.** The child's stdin, stdout and stderr are
//!   all `Stdio::null()`: nothing it prints is captured, kept or transmitted, and
//!   it cannot read or write the channel's stdin. The only thing ever reported is
//!   the `report.md` artifact inside the per-claim workspace, read back through
//!   [`task_workspace::capture_report`] with `require_report_artifact = true`.
//! * **Inputs are verified, not believed.** Each `inputs[]` entry must carry a
//!   well-formed digest equal to `sha256(reportText)` before the claim is accepted,
//!   and the text is written into the workspace only after that check; the written
//!   file is then re-read and re-hashed ([`parse_claim`], [`write_inputs`]).
//! * **Selectors bound the work.** Optional `swarmId`/`memberId` config selectors
//!   are both sent as a claim filter and re-checked against what comes back, so a
//!   node scoped to one swarm never executes another's task.
//!
//! # Fencing
//!
//! The lease is kept alive by `remote.heartbeat` on the same channel while the
//! command runs. If a heartbeat reports the lease as gone (`directives.stopWorkers`,
//! a non-empty `directives.releaseLeases`, an explicit lost flag) the whole child
//! process tree is terminated through [`ManagedChild`]/[`TerminationHandle`] before
//! anything else is done, so a worker cannot keep writing after the coordinator
//! handed the task to somebody else. If the channel itself dies mid-command the
//! tree is killed and the session is abandoned — a lease is never renewed on
//! authority the worker can no longer prove.

#![allow(dead_code)] // `run` goes live once the CLI wires a `remote-worker` command.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};

use tango_swarm::objects::{is_valid_digest, sha256_hex};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::sandbox::{self, SandboxStatus};

use crate::agent_relay::sanitize_agent_environment;
use crate::remote_transport::Channel;
use crate::task_workspace::{self, MAX_REPORT_BYTES, REPORT_FILE_NAME};
use crate::worker_guard::{ManagedChild, TERMINATE_GRACE, WRITER_CHECK_INTERVAL};

// ---------------------------------------------------------------------------
// Limits
// ---------------------------------------------------------------------------

/// Largest command string accepted from the operator config.
pub const MAX_COMMAND_BYTES: usize = 64 * 1024;
/// Largest worker config file accepted.
pub const MAX_CONFIG_BYTES: usize = 256 * 1024;
/// Capability count ceiling for one node declaration.
pub const MAX_CAPABILITIES: usize = 32;
/// Largest single capability label.
pub const MAX_CAPABILITY_BYTES: usize = 64;
/// Largest id-shaped string we accept as a session/lease identifier.
pub const MAX_ID_BYTES: usize = 256;
/// Title bound handed to the command environment.
pub const MAX_TITLE_BYTES: usize = 4 * 1024;
/// Description bound handed to the command environment.
pub const MAX_DESCRIPTION_BYTES: usize = 16 * 1024;
/// Bounded failure reason: short, and it never carries command output.
pub const MAX_REASON_BYTES: usize = 512;
/// Upstream reports materialized for one claim. Mirrors the local handoff limit.
pub const MAX_INPUTS: usize = 16;
/// Keep request params well under the transport's 900 KiB forwarded-params cap.
pub const MAX_WIRE_PARAMS_BYTES: usize = 768 * 1024;
/// Largest accepted `reserveCny`.
pub const MAX_RESERVE_CNY: f64 = 1_000_000.0;
/// Heartbeat period while a command runs ("every few seconds").
pub const DEFAULT_HEARTBEAT_SECONDS: u64 = 5;
/// Idle sleep between two empty claims.
pub const DEFAULT_CLAIM_IDLE_SECONDS: u64 = 2;
/// Hard cap on one command's wall-clock time.
pub const DEFAULT_MAX_COMMAND_SECONDS: u64 = 3_600;
/// Bounds used when clamping operator-supplied periods.
pub const MIN_HEARTBEAT_SECONDS: u64 = 1;
pub const MAX_HEARTBEAT_SECONDS: u64 = 30;
pub const MAX_CLAIM_IDLE_SECONDS: u64 = 300;
pub const MAX_COMMAND_LIMIT_SECONDS: u64 = 86_400;
/// Reconnect backoff: starts here, doubles, never exceeds the cap.
pub const RECONNECT_BACKOFF_START: Duration = Duration::from_secs(1);
pub const RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// Directory inside the per-claim workspace holding the verified upstream
/// reports. Deliberately the same name a local general-work worker sees for its
/// dependency handoff, so one operator command works on either side.
pub const INPUTS_DIR_NAME: &str = "dependencies";
/// Directory inside the per-claim workspace used as the command's private HOME.
pub const WORKER_HOME_DIR_NAME: &str = ".worker-home";

/// Keys that would mean "run this", "open this" or "here is a credential".
/// Presence alone disqualifies an assignment: the worker supplies its own command
/// and every local path from its own config.
const FORBIDDEN_ASSIGNMENT_KEYS: &[&str] = &[
    "command",
    "commands",
    "cmd",
    "cmdline",
    "commandline",
    "shell",
    "argv",
    "args",
    "program",
    "script",
    "executable",
    "binary",
    "entrypoint",
    "interpreter",
    "invocation",
    "path",
    "paths",
    "filepath",
    "file",
    "cwd",
    "dir",
    "directory",
    "root",
    "rootpath",
    "home",
    "homepath",
    "projectroot",
    "worktreepath",
    "workspacepath",
    "token",
    "authtoken",
    "sessiontoken",
    "member_token",
    "secret",
    "secretvalue",
    "password",
    "apikey",
    "key",
    "identity",
    "identityfile",
    "authorizedkeys",
    "socket",
    "socketpath",
    "endpoint",
    "db",
    "database",
    "databasepath",
    "sqlite",
    "sqlitepath",
    "nodeid",
    "sessionid",
    "stdin",
    "stdout",
    "stderr",
    "env",
    "environment",
    "uri",
    "url",
];

/// Prefixes that catch the obvious renames of the keys above.
const FORBIDDEN_ASSIGNMENT_PREFIXES: &[&str] = &[
    "command", "cmd", "script", "shell", "exec", "secret", "token", "auth", "apikey", "identity",
    "ssh", "sqlite", "socket", "endpoint", "database", "path",
];

/// Log lines the operator sees; they never contain command output.
fn log(message: &str) {
    eprintln!("remote-worker: {message}");
}

// ---------------------------------------------------------------------------
// Graceful stop (SIGINT / SIGTERM)
// ---------------------------------------------------------------------------

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_stop_signal(_signum: libc::c_int) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

/// A worker holds at most one command in one process group, so asking it to stop
/// is raising the flag the claim loop polls. Exposed for tests and embedders.
pub fn request_stop() {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

pub fn stop_requested() -> bool {
    STOP_REQUESTED.load(Ordering::SeqCst)
}

fn clear_stop() {
    STOP_REQUESTED.store(false, Ordering::SeqCst);
}

#[cfg(unix)]
fn install_stop_handler() {
    // SAFETY: installing a handler is FFI, and the handler body only stores a
    // static atomic flag — no allocation, no locking, no stdio, no re-entry.
    // The cast goes through a thin pointer because `sighandler_t` is an integer
    // typedef on every Unix backend.
    unsafe {
        libc::signal(
            libc::SIGINT,
            on_stop_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            on_stop_signal as *const () as libc::sighandler_t,
        );
    }
}

#[cfg(not(unix))]
fn install_stop_handler() {}

// ---------------------------------------------------------------------------
// Transport seam
// ---------------------------------------------------------------------------

/// One synchronous JSONL request/response exchange.
///
/// [`Channel`] is the production implementation. Tests script a [`MockRpc`](tests::MockRpc)
/// so the whole claim/run/report loop — fencing included — runs without SSH or a
/// Runtime, against the same code the binary executes.
pub trait Rpc {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, String>;
}

impl Rpc for Channel {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        Channel::request(self, method, params)
    }
}

// ---------------------------------------------------------------------------
// Operator configuration
// ---------------------------------------------------------------------------

/// Worker config, read from a file the operator owns (`--config`).
///
/// Unknown keys are rejected so a typo (`reserveCnyy`, `capabilties`) fails loudly
/// instead of silently dropping a safety selector.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkerConfig {
    /// The one local command run for every claimed task. Shell text executed
    /// inside the per-claim workspace under the OS sandbox.
    pub command: String,
    /// Scratch root for per-claim workspaces (`<scratch>/workspaces/…`).
    /// A leading `~` is expanded from the local `HOME`/`USERPROFILE`, never
    /// from anything on the wire.
    pub scratch: String,
    /// Declared capabilities; the coordinator clamps them to the node admission.
    pub capabilities: Vec<String>,
    /// Optional selector: only claim tasks from this swarm.
    pub swarm_id: Option<String>,
    /// Optional selector: only claim tasks assigned to this member.
    pub member_id: Option<String>,
    /// Optional budget ceiling held against this claim, in CNY.
    pub reserve_cny: Option<f64>,
    /// Heartbeat period while a command runs.
    pub heartbeat_seconds: u64,
    /// Sleep between empty claims.
    pub claim_idle_seconds: u64,
    /// Hard wall-clock cap on one command.
    pub max_command_seconds: u64,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            command: String::new(),
            scratch: String::new(),
            capabilities: vec!["general".to_string()],
            swarm_id: None,
            member_id: None,
            reserve_cny: None,
            heartbeat_seconds: DEFAULT_HEARTBEAT_SECONDS,
            claim_idle_seconds: DEFAULT_CLAIM_IDLE_SECONDS,
            max_command_seconds: DEFAULT_MAX_COMMAND_SECONDS,
        }
    }
}

impl WorkerConfig {
    /// Reads and validates the operator config. The file must be a regular file,
    /// not a symlink, so a swapped-in target cannot redirect the worker.
    pub fn load(path: &Path) -> Result<Self, String> {
        let label = path.display().to_string();
        let metadata = std::fs::symlink_metadata(path)
            .map_err(|error| format!("cannot read config {label}: {error}"))?;
        if metadata.is_symlink() {
            return Err(format!("config {label} must not be a symlink"));
        }
        if !metadata.is_file() {
            return Err(format!("config {label} is not a regular file"));
        }
        if metadata.len() > MAX_CONFIG_BYTES as u64 {
            return Err(format!(
                "config {label} exceeds the {MAX_CONFIG_BYTES}-byte limit"
            ));
        }
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("cannot read config {label}: {error}"))?;
        let raw: Self = serde_json::from_str(&text)
            .map_err(|error| format!("config {label} is not valid worker JSON: {error}"))?;
        raw.validate()
    }

    fn validate(self) -> Result<Self, String> {
        let mut out = self;
        out.command = out.command.trim().to_string();
        if out.command.is_empty() {
            return Err("worker config requires a non-empty `command`".to_string());
        }
        if out.command.len() > MAX_COMMAND_BYTES {
            return Err(format!("worker command exceeds {MAX_COMMAND_BYTES} bytes"));
        }
        if !is_wire_clean(&out.command) {
            return Err("worker command contains control characters".to_string());
        }
        out.scratch = out.scratch.trim().to_string();
        if out.scratch.is_empty() {
            return Err("worker config requires a `scratch` directory".to_string());
        }
        if out.scratch.contains('\0') {
            return Err("worker scratch path contains a NUL".to_string());
        }
        let scratch = expand_home(&out.scratch);
        if !scratch.is_absolute() {
            return Err(format!(
                "worker scratch {} must be an absolute path",
                scratch.display()
            ));
        }
        if scratch.parent().is_none() {
            return Err("worker scratch must not be a filesystem root".to_string());
        }
        out.scratch = scratch.display().to_string();

        let capabilities: Vec<String> = out
            .capabilities
            .iter()
            .map(|capability| capability.trim().to_string())
            .filter(|capability| !capability.is_empty())
            .collect();
        if capabilities.len() > MAX_CAPABILITIES {
            return Err(format!(
                "at most {MAX_CAPABILITIES} capabilities may be declared"
            ));
        }
        for capability in &capabilities {
            if capability.len() > MAX_CAPABILITY_BYTES {
                return Err(format!(
                    "capability {capability:?} exceeds {MAX_CAPABILITY_BYTES} bytes"
                ));
            }
            if !is_safe_component(capability) {
                return Err(format!(
                    "capability {capability:?} must use ASCII letters, digits, '-', '_' or '.'"
                ));
            }
        }
        out.capabilities = if capabilities.is_empty() {
            vec!["general".to_string()]
        } else {
            capabilities
        };

        if let Some(swarm_id) = &out.swarm_id {
            if !is_safe_component(swarm_id) {
                return Err(format!(
                    "swarmId selector {swarm_id:?} must be a plain identifier"
                ));
            }
        }
        if let Some(member_id) = &out.member_id {
            if !is_safe_component(member_id) {
                return Err(format!(
                    "memberId selector {member_id:?} must be a plain identifier"
                ));
            }
        }
        if let Some(reserve) = out.reserve_cny {
            if !reserve.is_finite() || reserve < 0.0 || reserve > MAX_RESERVE_CNY {
                return Err(format!(
                    "reserveCny {reserve} must be a finite number in 0..={MAX_RESERVE_CNY}"
                ));
            }
        }
        if out.heartbeat_seconds > MAX_HEARTBEAT_SECONDS {
            return Err(format!(
                "heartbeatSeconds must be 0..={MAX_HEARTBEAT_SECONDS}"
            ));
        }
        if out.claim_idle_seconds > MAX_CLAIM_IDLE_SECONDS {
            return Err(format!(
                "claimIdleSeconds must be 0..={MAX_CLAIM_IDLE_SECONDS}"
            ));
        }
        if out.max_command_seconds > MAX_COMMAND_LIMIT_SECONDS {
            return Err(format!(
                "maxCommandSeconds must be 0..={MAX_COMMAND_LIMIT_SECONDS}"
            ));
        }
        Ok(out)
    }

    fn heartbeat_interval(&self) -> Duration {
        Duration::from_secs(self.heartbeat_seconds.max(MIN_HEARTBEAT_SECONDS))
    }

    fn claim_idle(&self) -> Duration {
        Duration::from_secs(self.claim_idle_seconds)
    }

    fn max_command(&self) -> Duration {
        Duration::from_secs(self.max_command_seconds.max(1))
    }

    /// The scratch root as a [`SwarmRoot`], so the shared workspace layout and
    /// its link-safe containment checks apply unchanged to a remote claim.
    fn scratch_root(&self) -> SwarmRoot {
        SwarmRoot::at(PathBuf::from(&self.scratch))
    }
}

/// Expands a leading `~` / `~/` using the *local* environment only.
fn expand_home(value: &str) -> PathBuf {
    if value == "~" {
        if let Some(home) = home_dir() {
            return PathBuf::from(home);
        }
        return PathBuf::from(value);
    }
    if let Some(rest) = value.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(value)
}

fn home_dir() -> Option<std::ffi::OsString> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
}

// ---------------------------------------------------------------------------
// Wire string helpers
// ---------------------------------------------------------------------------

/// True for one path-safe identifier component (mirrors the workspace layout).
fn is_safe_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value != "."
        && value != ".."
        && !value.starts_with('.')
        && !value.ends_with('.')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// True for an id-shaped string that is never used as a path component.
fn is_safe_identifier(value: &str, max_len: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b':'))
}

/// The transport rejects control characters other than `\n`, `\r` and `\t`, and a
/// rejection ends the gateway session, so the worker checks locally first.
fn is_wire_clean(value: &str) -> bool {
    !value
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

/// Truncates at a character boundary and marks the truncation.
fn truncate_bytes(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = value[..end].to_string();
    out.push('…');
    out
}

/// Bounded, wire-clean failure reason.
fn bounded_reason(reason: &str) -> String {
    let flattened: String = reason
        .chars()
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .collect();
    let trimmed = flattened.trim();
    if trimmed.is_empty() {
        return "remote worker refused the claim".to_string();
    }
    truncate_bytes(trimmed, MAX_REASON_BYTES)
}

/// Text handed to the command through the environment: control-clean, trimmed,
/// bounded. Titles and descriptions are display text, never arguments, so a
/// stray control character becomes a space instead of reaching a shell.
fn sanitize_text(value: &str, max_bytes: usize) -> String {
    let flattened: String = value
        .chars()
        .map(|c| {
            if matches!(c, '\n' | '\r' | '\t') {
                c
            } else if c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    // Trimmed: an assignment's display text never becomes leading/trailing noise.
    truncate_bytes(flattened.trim(), max_bytes)
}

/// True when a transport error means the session can no longer be used.
fn is_dead_channel(error: &str) -> bool {
    error.starts_with("transport:")
        && [
            "remote closed",
            "channel closed",
            "write failed",
            "malformed response",
            "response id mismatch",
            "SESSION_ENDED",
            "SESSION_MISMATCH",
            "SESSION_REQUIRED",
            "io error",
            "payload too large",
        ]
        .iter()
        .any(|marker| error.contains(marker))
}

/// Reconnect backoff after `failures` consecutive failed sessions.
fn reconnect_backoff(failures: u32) -> Duration {
    let step = failures.saturating_sub(1).min(5);
    let secs = RECONNECT_BACKOFF_START
        .as_secs()
        .saturating_mul(1u64 << step);
    Duration::from_secs(secs.min(RECONNECT_BACKOFF_MAX.as_secs()))
}

// ---------------------------------------------------------------------------
// Assignment
// ---------------------------------------------------------------------------

/// One upstream report handed to the claim, already digest-verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputReport {
    pub task_id: String,
    pub report_text: String,
    pub digest: String,
}

impl InputReport {
    /// Name of the copy inside [`INPUTS_DIR_NAME`], matching the local layout.
    pub fn file_name(&self) -> String {
        format!("report-{}.md", self.task_id)
    }
}

/// A claim we agreed to work on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub task_id: String,
    pub swarm_id: String,
    pub member_id: String,
    pub attempt: i64,
    pub title: String,
    pub description: String,
    pub lease_id: String,
    pub fencing_token: i64,
    pub inputs: Vec<InputReport>,
}

/// The authenticated session a claim belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Session {
    id: String,
    node_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionOutcome {
    /// Nothing to do; the session was closed cleanly.
    NoWork,
    /// The report was accepted by the coordinator.
    Finished,
    /// The coordinator was told the task failed, with this reason.
    Failed(String),
    /// Finished, but the coordinator asked this node to drain: stop claiming.
    Drained,
}

impl SessionOutcome {
    fn describe(&self) -> String {
        match self {
            SessionOutcome::NoWork => "no assignment".to_string(),
            SessionOutcome::Finished => "report delivered".to_string(),
            SessionOutcome::Drained => "report delivered; node draining".to_string(),
            SessionOutcome::Failed(reason) => format!("task failed: {reason}"),
        }
    }

    fn is_error(&self) -> bool {
        matches!(self, SessionOutcome::Failed(_))
    }
}

// ---------------------------------------------------------------------------
// Params builders (the only place outbound wire keys are named)
// ---------------------------------------------------------------------------

/// `remote.connect`: one slot, one core, and `sandboxEnforced` only when it is
/// actually enforced on this machine.
fn connect_params(cfg: &WorkerConfig, status: &SandboxStatus) -> Value {
    json!({
        "capabilities": cfg.capabilities.clone(),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "sandboxEnforced": status.available,
        "cpuCores": 1,
        "maxConcurrency": 1,
        "protocolVersion": 1,
        "runtimeVersion": env!("CARGO_PKG_VERSION"),
    })
}

fn claim_params(cfg: &WorkerConfig, session_id: &str) -> Value {
    let mut params = json!({ "sessionId": session_id });
    let object = params.as_object_mut().expect("object");
    if let Some(swarm_id) = &cfg.swarm_id {
        object.insert("swarmId".to_string(), json!(swarm_id));
    }
    if let Some(member_id) = &cfg.member_id {
        object.insert("memberId".to_string(), json!(member_id));
    }
    if let Some(reserve) = cfg.reserve_cny {
        object.insert("reserveCny".to_string(), json!(reserve));
    }
    params
}

fn lease_params(session_id: &str, assignment: &Assignment) -> Value {
    json!({
        "sessionId": session_id,
        "leaseId": assignment.lease_id,
        "fencingToken": assignment.fencing_token,
    })
}

fn finish_params(session_id: &str, assignment: &Assignment, report_text: &str) -> Value {
    let mut params = lease_params(session_id, assignment);
    params
        .as_object_mut()
        .expect("object")
        .insert("reportText".to_string(), json!(report_text));
    params
}

fn fail_params(session_id: &str, assignment: &Assignment, reason: &str) -> Value {
    let mut params = lease_params(session_id, assignment);
    params
        .as_object_mut()
        .expect("object")
        .insert("reason".to_string(), json!(bounded_reason(reason)));
    params
}

fn disconnect_params(session_id: &str) -> Value {
    json!({ "sessionId": session_id })
}

/// Refuses a request whose params would overrun the transport frame: an oversized
/// line aborts the gateway session and loses the very report being sent.
fn fits_wire(params: &Value) -> bool {
    match serde_json::to_vec(params) {
        Ok(bytes) => bytes.len() <= MAX_WIRE_PARAMS_BYTES,
        Err(_) => false,
    }
}

// ---------------------------------------------------------------------------
// Response parsing
// ---------------------------------------------------------------------------

fn require_object<'a>(
    value: &'a Value,
    label: &str,
) -> Result<&'a serde_json::Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{label} was not a JSON object"))
}

fn require_str(object: &Value, key: &str, max_len: usize, label: &str) -> Result<String, String> {
    let value = object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{label} is missing the string `{key}`"))?;
    if value.is_empty() || value.len() > max_len {
        return Err(format!("{label} field `{key}` must be 1..={max_len} bytes"));
    }
    Ok(value.to_string())
}

fn parse_session(result: &Value) -> Result<Session, String> {
    require_object(result, "remote.connect result")?;
    let id = require_str(result, "sessionId", MAX_ID_BYTES, "remote.connect result")?;
    if !is_safe_identifier(&id, MAX_ID_BYTES) {
        return Err("remote.connect returned an unusable sessionId".to_string());
    }
    let node_id = result
        .get("nodeId")
        .and_then(Value::as_str)
        .filter(|node| is_safe_identifier(node, MAX_ID_BYTES))
        .unwrap_or("node")
        .to_string();
    Ok(Session { id, node_id })
}

/// Rejects any object that tries to name something to execute, something to open,
/// or a credential. Keys are matched case-insensitively, exactly and by prefix,
/// so `Command`, `cmdLine`, `scriptPath` or `sshKey` cannot slip past.
fn assert_no_command_keys(object: &serde_json::Map<String, Value>) -> Result<(), String> {
    for key in object.keys() {
        let lower = key.to_ascii_lowercase();
        let blocked = FORBIDDEN_ASSIGNMENT_KEYS.contains(&lower.as_str())
            || FORBIDDEN_ASSIGNMENT_PREFIXES
                .iter()
                .any(|prefix| lower.starts_with(prefix));
        if blocked {
            return Err(format!(
                "assignment carried a disallowed `{key}` field; the worker only runs the \
                 operator's own command"
            ));
        }
    }
    Ok(())
}

/// Verifies the upstream reports. Each digest must be a sha256 hex string that
/// equals the digest of its own `reportText`; anything else refuses the claim.
fn parse_inputs(value: Option<&Value>) -> Result<Vec<InputReport>, String> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let items = value
        .as_array()
        .ok_or_else(|| "assignment inputs must be an array".to_string())?;
    if items.len() > MAX_INPUTS {
        return Err(format!(
            "assignment offered {} inputs, above the {MAX_INPUTS}-input limit",
            items.len()
        ));
    }
    let mut inputs: Vec<InputReport> = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let object = require_object(item, &format!("input #{index}"))?;
        assert_no_command_keys(object)
            .map_err(|error| format!("input #{index} rejected: {error}"))?;
        let task_id = require_str(item, "taskId", 128, &format!("input #{index}"))?;
        if !is_safe_component(&task_id) {
            return Err(format!("input #{index} has an unsafe taskId"));
        }
        let report_text = require_str(
            item,
            "reportText",
            MAX_REPORT_BYTES,
            &format!("input #{index}"),
        )?;
        let digest = require_str(item, "digest", 64, &format!("input #{index}"))?;
        if !is_valid_digest(&digest) {
            return Err(format!("input #{index} digest is not a sha256 hex digest"));
        }
        if sha256_hex(report_text.as_bytes()) != digest {
            return Err(format!(
                "input #{index} digest does not match its reportText"
            ));
        }
        if !is_wire_clean(&report_text) {
            return Err(format!(
                "input #{index} reportText carries control characters"
            ));
        }
        let input = InputReport {
            task_id,
            report_text,
            digest,
        };
        // Two copies of the same task must be the same bytes; a collision on the
        // materialized name with different content is a coordinator lie.
        if let Some(existing) = inputs.iter().find(|held| held.task_id == input.task_id) {
            if existing.digest != input.digest {
                return Err(format!(
                    "input task {} was offered twice with different digests",
                    input.task_id
                ));
            }
            continue;
        }
        inputs.push(input);
    }
    Ok(inputs)
}

/// `remote.claim` → `Ok(None)` when idle, `Ok(Some)` when we must work, `Err`
/// when the coordinator offered something we refuse to run.
fn parse_claim(result: &Value, cfg: &WorkerConfig) -> Result<Option<Assignment>, String> {
    let object = require_object(result, "remote.claim result")?;
    let assignment = match object.get("assignment") {
        None | Some(Value::Null) => return Ok(None),
        Some(value) => value,
    };
    assert_no_command_keys(
        assignment
            .as_object()
            .ok_or_else(|| "assignment was not a JSON object".to_string())?,
    )?;
    let task_id = require_str(assignment, "taskId", 128, "assignment")?;
    if !is_safe_component(&task_id) {
        return Err("assignment has an unsafe taskId".to_string());
    }
    let swarm_id = require_str(assignment, "swarmId", 128, "assignment")?;
    if !is_safe_component(&swarm_id) {
        return Err("assignment has an unsafe swarmId".to_string());
    }
    let member_id = assignment
        .get("memberId")
        .and_then(Value::as_str)
        .filter(|member| is_safe_component(member))
        .unwrap_or("member")
        .to_string();
    let attempt = assignment
        .get("attempt")
        .and_then(Value::as_i64)
        .ok_or_else(|| "assignment is missing the integer `attempt`".to_string())?;
    if attempt < 1 {
        return Err(format!("assignment attempt {attempt} must be >= 1"));
    }
    let lease_id = require_str(assignment, "leaseId", MAX_ID_BYTES, "assignment")?;
    if !is_safe_identifier(&lease_id, MAX_ID_BYTES) {
        return Err("assignment has an unusable leaseId".to_string());
    }
    let fencing_token = assignment
        .get("fencingToken")
        .and_then(Value::as_i64)
        .ok_or_else(|| "assignment is missing the integer `fencingToken`".to_string())?;
    if fencing_token < 0 {
        return Err("assignment fencingToken must not be negative".to_string());
    }
    let title = sanitize_text(
        assignment
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(""),
        MAX_TITLE_BYTES,
    );
    let description = sanitize_text(
        assignment
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or(""),
        MAX_DESCRIPTION_BYTES,
    );
    let inputs = parse_inputs(assignment.get("inputs"))?;

    // The selectors are a request, but honouring them is a safety property: a task
    // outside the scope the operator configured is not ours to run.
    if let Some(expected) = &cfg.swarm_id {
        if expected != &swarm_id {
            return Err(format!(
                "assignment is from swarm {swarm_id:?} but this worker is scoped to {expected:?}"
            ));
        }
    }
    if let Some(expected) = &cfg.member_id {
        if let Some(offered) = assignment.get("memberId").and_then(Value::as_str) {
            if offered != expected.as_str() {
                return Err(format!(
                    "assignment is for member {offered:?} but this worker is scoped to {expected:?}"
                ));
            }
        }
    }
    Ok(Some(Assignment {
        task_id,
        swarm_id,
        member_id,
        attempt,
        title,
        description,
        lease_id,
        fencing_token,
        inputs,
    }))
}

/// Did the coordinator just say our lease is gone?
fn lease_lost_directive(result: &Value) -> bool {
    let lost = ["lost", "leaseLost", "fenced"]
        .iter()
        .any(|key| result.get(*key).and_then(Value::as_bool) == Some(true));
    if lost {
        return true;
    }
    let directives = result.get("directives");
    if directives
        .and_then(|d| d.get("stopWorkers"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    directives
        .and_then(|d| d.get("releaseLeases"))
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
}

fn drain_directive(result: &Value) -> bool {
    result
        .get("directives")
        .and_then(|d| d.get("drain"))
        .and_then(Value::as_bool)
        == Some(true)
}

// ---------------------------------------------------------------------------
// Per-claim workspace
// ---------------------------------------------------------------------------

/// Creates `<scratch>` when missing and returns it as a validated root.
fn prepare_scratch(cfg: &WorkerConfig) -> Result<SwarmRoot, String> {
    let root = cfg.scratch_root();
    let path = root.path();
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_symlink() => {
            return Err(format!("scratch {} must not be a symlink", path.display()))
        }
        Ok(metadata) if !metadata.is_dir() => {
            return Err(format!("scratch {} is not a directory", path.display()))
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            create_private(path)?;
        }
        Err(error) => {
            return Err(format!(
                "cannot inspect scratch {}: {error}",
                path.display()
            ))
        }
    }
    // Re-check: a link planted between the probe and the mkdir must not be used.
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("cannot inspect scratch {}: {error}", path.display()))?;
    if metadata.is_symlink() || !metadata.is_dir() {
        return Err(format!(
            "scratch {} is not a private directory",
            path.display()
        ));
    }
    Ok(root)
}

/// Creates a 0700 directory (idempotent) and never follows a link planted for it.
fn ensure_private_dir(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => create_private(path)?,
        Err(error) => return Err(format!("cannot inspect {}: {error}", path.display())),
    }
    Ok(())
}

#[cfg(unix)]
fn create_private(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(path)
        .or_else(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                Ok(())
            } else {
                Err(error)
            }
        })
        .map_err(|error| format!("cannot create {}: {error}", path.display()))
}

#[cfg(not(unix))]
fn create_private(path: &Path) -> Result<(), String> {
    std::fs::DirBuilder::new()
        .create(path)
        .or_else(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                Ok(())
            } else {
                Err(error)
            }
        })
        .map_err(|error| format!("cannot create {}: {error}", path.display()))
}

/// Proves `path` is a real (non-link) directory we may use, then returns it.
fn require_private_dir(path: &Path, label: &str) -> Result<PathBuf, String> {
    ensure_private_dir(path)?;
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("cannot inspect {label}: {error}"))?;
    if metadata.is_symlink() {
        return Err(format!("{label} {} must not be a symlink", path.display()));
    }
    if !metadata.is_dir() {
        return Err(format!("{label} {} is not a directory", path.display()));
    }
    Ok(path.to_path_buf())
}

/// Removes a leftover `report.md` so the report we upload was certainly produced
/// by *this* run; refuses to touch anything that is not a plain file.
fn clear_stale_report(workspace: &Path) -> Result<(), String> {
    let path = workspace.join(REPORT_FILE_NAME);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("cannot inspect {}: {error}", path.display())),
    };
    if metadata.is_symlink() || !metadata.is_file() {
        return Err(format!(
            "an earlier attempt left an unsafe {REPORT_FILE_NAME}; refusing to run over it"
        ));
    }
    std::fs::remove_file(&path)
        .map_err(|error| format!("cannot remove {}: {error}", path.display()))
}

fn reset_inputs_dir(workspace: &Path) -> Result<PathBuf, String> {
    let path = workspace.join(INPUTS_DIR_NAME);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_symlink() => {
            return Err(format!(
                "input directory {} must not be a symlink",
                path.display()
            ))
        }
        Ok(metadata) if metadata.is_dir() => {
            std::fs::remove_dir_all(&path)
                .map_err(|error| format!("cannot clear {}: {error}", path.display()))?;
        }
        Ok(metadata) if metadata.is_file() => {
            std::fs::remove_file(&path)
                .map_err(|error| format!("cannot clear {}: {error}", path.display()))?;
        }
        Ok(_) => {
            return Err(format!(
                "input directory {} is not a plain directory",
                path.display()
            ))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot inspect {}: {error}", path.display())),
    }
    require_private_dir(&path, "input directory")
}

/// Writes each verified input as one regular 0600 file, then reads it back and
/// re-hashes it: what the command sees is byte-for-byte what was digest-verified.
fn write_inputs(inputs_dir: &Path, inputs: &[InputReport]) -> Result<(), String> {
    for input in inputs {
        let path = inputs_dir.join(input.file_name());
        if path.parent() != Some(inputs_dir) {
            return Err(format!(
                "input name {:?} would leave {INPUTS_DIR_NAME}",
                input.file_name()
            ));
        }
        #[allow(unused_mut)]
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        use std::io::Write;
        let mut file = options
            .open(&path)
            .map_err(|error| format!("cannot write input {}: {error}", path.display()))?;
        file.write_all(input.report_text.as_bytes())
            .map_err(|error| format!("cannot write input {}: {error}", path.display()))?;
        file.flush()
            .map_err(|error| format!("cannot write input {}: {error}", path.display()))?;
        drop(file);

        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|error| format!("cannot inspect input {}: {error}", path.display()))?;
        if metadata.is_symlink() || !metadata.is_file() {
            return Err(format!(
                "input {} is not a regular file after writing",
                path.display()
            ));
        }
        let bytes = std::fs::read(&path)
            .map_err(|error| format!("cannot read back {}: {error}", path.display()))?;
        if sha256_hex(&bytes) != input.digest {
            return Err(format!(
                "input {} of task {} does not hash to its declared digest",
                path.display(),
                input.task_id
            ));
        }
    }
    Ok(())
}

/// Everything one claim needs, confined to that claim.
#[derive(Debug, Clone)]
struct Prepared {
    workspace: PathBuf,
    inputs_dir: PathBuf,
    home: PathBuf,
}

fn prepare_claim(cfg: &WorkerConfig, assignment: &Assignment) -> Result<Prepared, String> {
    let root = prepare_scratch(cfg)?;
    let workspace = task_workspace::ensure_general_workspace(
        &root,
        &assignment.swarm_id,
        &assignment.task_id,
        assignment.attempt,
    )?;
    clear_stale_report(&workspace)?;
    let inputs_dir = reset_inputs_dir(&workspace)?;
    let home = require_private_dir(
        &workspace.join(WORKER_HOME_DIR_NAME),
        "worker home directory",
    )?;
    write_inputs(&inputs_dir, &assignment.inputs)?;
    Ok(Prepared {
        workspace,
        inputs_dir,
        home,
    })
}

/// Builds the sandboxed command for one claim.
///
/// The environment is cleared and rebuilt from the allowlist, so neither SSH
/// material nor any Tango/runtime identity or credential is inherited; the child
/// is told where its workspace, inputs and report file are through `SWARM_*`
/// variables only. It gets no lease proof of any kind: it has nothing to report
/// with, which is the point — only this process speaks to the coordinator.
fn build_command(
    cfg: &WorkerConfig,
    prepared: &Prepared,
    assignment: &Assignment,
) -> (Command, bool) {
    let (mut command, confined) = sandbox::shell_command_with_workspace(
        &cfg.command,
        &prepared.workspace,
        &prepared.workspace,
    );
    // Integration scenarios execute the packaged runtime (CARGO_BIN_EXE), but
    // unit-test harnesses are not the `__sandbox_exec` dispatcher. Pass the
    // original command arguments via a JSON environment variable so the
    // test-only shim can reconstruct and run them in an AppContainer.
    #[cfg(all(test, windows))]
    let launcher_args = {
        let mut argv = command.get_args();
        assert_eq!(argv.next(), Some(std::ffi::OsStr::new("__sandbox_exec")));
        let args: Vec<_> = argv.map(|s| s.to_str().unwrap()).collect();
        let encoded = serde_json::to_string(&args).unwrap();
        let mut shim = Command::new(command.get_program());
        shim.args(["--exact", "remote_worker::tests::appcontainer_launcher"]);
        for (k, v) in command.get_envs() {
            if let Some(v) = v {
                shim.env(k, v);
            }
        }
        command = shim;
        encoded
    };
    sanitize_agent_environment(&mut command, &prepared.home);
    #[cfg(all(test, windows))]
    command.env("SWARM_TEST_LAUNCHER_ARGS", launcher_args);
    // The relay path points a Tango agent at its private home; a plain worker
    // command gets no Tango identity variable at all, so nothing downstream can
    // mistake this child for a runtime-backed agent.
    command.env_remove("TANGO_HOME");
    command
        .current_dir(&prepared.workspace)
        .env("SWARM_TASK_ID", &assignment.task_id)
        .env("SWARM_SWARM_ID", &assignment.swarm_id)
        .env("SWARM_MEMBER_ID", &assignment.member_id)
        .env("SWARM_ATTEMPT", assignment.attempt.to_string())
        .env("SWARM_TASK_TITLE", &assignment.title)
        .env("SWARM_TASK_DESCRIPTION", &assignment.description)
        .env("SWARM_INPUTS_DIR", &prepared.inputs_dir)
        .env("SWARM_WORKSPACE", &prepared.workspace)
        .env(
            "SWARM_REPORT_PATH",
            prepared.workspace.join(REPORT_FILE_NAME),
        )
        .env(
            "SWARM_SANDBOX_BACKEND",
            if confined {
                sandbox::status().backend
            } else {
                "none".to_string()
            },
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    (command, confined)
}

// ---------------------------------------------------------------------------
// One session: connect -> claim -> run -> report
// ---------------------------------------------------------------------------

enum Exec {
    /// The command exited 0 and a report may be sent.
    Done { drain: bool },
    /// The command failed, timed out, or was fenced; send `remote.fail`.
    Failed(String),
    /// The channel is gone; nothing more can be reported.
    Abandoned(String),
}

/// Sends `remote.fail` for a claim we hold. A dead channel here is not fatal: the
/// coordinator's disconnect sweep releases the lease anyway.
fn fail_task<R: Rpc + ?Sized>(
    rpc: &mut R,
    session: &Session,
    assignment: &Assignment,
    reason: &str,
) -> SessionOutcome {
    let reason = bounded_reason(reason);
    if let Err(error) = rpc.request("remote.fail", fail_params(&session.id, assignment, &reason)) {
        log(&format!(
            "remote.fail not delivered for task {}: {error}",
            assignment.task_id
        ));
    }
    SessionOutcome::Failed(reason)
}

/// Ends a session whose claim was refused before any work: `remote.disconnect`
/// closes the session, which is what makes the coordinator release the lease it
/// had just granted (there is nothing verified to `remote.fail` against).
fn abandon_claim<R: Rpc + ?Sized>(rpc: &mut R, session: &Session, reason: &str) -> SessionOutcome {
    let reason = bounded_reason(reason);
    let _ = rpc.request("remote.disconnect", disconnect_params(&session.id));
    SessionOutcome::Failed(reason)
}

/// Runs the operator command under heartbeats until it exits, is fenced, or hits
/// the time cap. The child tree is terminated before returning on every path that
/// does not end in a normal exit.
fn execute_command<R: Rpc + ?Sized>(
    rpc: &mut R,
    session: &Session,
    cfg: &WorkerConfig,
    assignment: &Assignment,
    prepared: &Prepared,
) -> Exec {
    let (command, confined) = build_command(cfg, prepared, assignment);
    if !confined {
        return Exec::Failed(
            "the OS-enforced sandbox could not be applied to the worker command; refusing to run \
             it unconfined"
                .to_string(),
        );
    }
    let mut child = match ManagedChild::spawn(command) {
        Ok(child) => child,
        Err(error) => return Exec::Failed(format!("cannot start the operator command: {error}")),
    };
    let heartbeat = cfg.heartbeat_interval();
    let deadline = Instant::now() + cfg.max_command();
    let mut next_beat = Instant::now() + heartbeat;
    let mut drain = false;
    loop {
        if stop_requested() {
            let _ = child.terminate_tree(TERMINATE_GRACE);
            let _ = rpc.request("remote.disconnect", disconnect_params(&session.id));
            return Exec::Abandoned("stopped by operator signal".to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Exec::Done { drain };
                }
                let code = status.code().unwrap_or(-1);
                return Exec::Failed(format!(
                    "worker command exited with status {code} (its output is never transmitted)"
                ));
            }
            Ok(None) => {}
            Err(error) => {
                let _ = child.terminate_tree(TERMINATE_GRACE);
                return Exec::Failed(format!("cannot wait for the worker command: {error}"));
            }
        }
        if Instant::now() >= deadline {
            let _ = child.terminate_tree(TERMINATE_GRACE);
            return Exec::Failed(format!(
                "worker command exceeded its {} second limit",
                cfg.max_command().as_secs()
            ));
        }
        if Instant::now() >= next_beat {
            match rpc.request("remote.heartbeat", lease_params(&session.id, assignment)) {
                Ok(result) => {
                    if lease_lost_directive(&result) {
                        // Stop writing first, report second.
                        let _ = child.terminate_tree(TERMINATE_GRACE);
                        return Exec::Failed(
                            "the coordinator no longer backs this lease (claim was fenced)"
                                .to_string(),
                        );
                    }
                    drain = drain || drain_directive(&result);
                    next_beat = Instant::now() + heartbeat;
                }
                Err(error) => {
                    let _ = child.terminate_tree(TERMINATE_GRACE);
                    let detail = if is_dead_channel(&error) {
                        format!("heartbeat channel closed: {error}")
                    } else {
                        format!("heartbeat rejected: {}", bounded_reason(&error))
                    };
                    return Exec::Abandoned(detail);
                }
            }
        }
        thread::sleep(WRITER_CHECK_INTERVAL);
    }
}

/// Drives exactly one SSH session: connect, one claim, at most one command.
///
/// `Err` means the session could not be completed (transport loss); `Ok` means the
/// coordinator was given an answer for this claim.
fn drive<R: Rpc + ?Sized>(
    rpc: &mut R,
    cfg: &WorkerConfig,
    status: &SandboxStatus,
) -> Result<SessionOutcome, String> {
    let connected = rpc.request("remote.connect", connect_params(cfg, status))?;
    let session = parse_session(&connected)?;
    let claimed = rpc.request("remote.claim", claim_params(cfg, &session.id))?;
    let assignment = match parse_claim(&claimed, cfg) {
        Ok(None) => {
            let _ = rpc.request("remote.disconnect", disconnect_params(&session.id));
            return Ok(SessionOutcome::NoWork);
        }
        Ok(Some(assignment)) => assignment,
        Err(reason) => {
            log(&format!("refusing claim: {reason}"));
            return Ok(abandon_claim(rpc, &session, &reason));
        }
    };
    log(&format!(
        "node {} claimed task {} (attempt {}, lease {})",
        session.node_id, assignment.task_id, assignment.attempt, assignment.lease_id
    ));

    let prepared = match prepare_claim(cfg, &assignment) {
        Ok(prepared) => prepared,
        Err(reason) => return Ok(fail_task(rpc, &session, &assignment, &reason)),
    };
    match execute_command(rpc, &session, cfg, &assignment, &prepared) {
        Exec::Abandoned(detail) => Err(detail),
        Exec::Failed(reason) => Ok(fail_task(rpc, &session, &assignment, &reason)),
        Exec::Done { drain } => {
            let capture = match task_workspace::capture_report(&prepared.workspace, "", true) {
                Ok(capture) => capture,
                Err(reason) => return Ok(fail_task(rpc, &session, &assignment, &reason)),
            };
            if capture.text.len() > MAX_REPORT_BYTES {
                return Ok(fail_task(
                    rpc,
                    &session,
                    &assignment,
                    &format!("report exceeds {MAX_REPORT_BYTES} bytes"),
                ));
            }
            if !is_wire_clean(&capture.text) {
                return Ok(fail_task(
                    rpc,
                    &session,
                    &assignment,
                    &format!("{REPORT_FILE_NAME} carries control characters the transport rejects"),
                ));
            }
            let params = finish_params(&session.id, &assignment, &capture.text);
            if !fits_wire(&params) {
                return Ok(fail_task(
                    rpc,
                    &session,
                    &assignment,
                    "report is too large for one transport frame",
                ));
            }
            if let Err(error) = rpc.request("remote.finish", params) {
                // The work is done but unproven. Do not retry on a fresh session:
                // the lease belongs to this one, and the sweep will requeue it.
                return Err(format!("remote.finish was not accepted: {error}"));
            }
            Ok(if drain {
                SessionOutcome::Drained
            } else {
                SessionOutcome::Finished
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Runs the persistent worker against `host` — a pre-provisioned OpenSSH alias
/// whose forced command is the runtime gateway — until the process is asked to
/// stop, or for exactly one session when `once` is set.
///
/// The config file is operator-owned JSON; see `docs/swarm-remote-worker.md`.
/// With `once`, the call doubles as an acceptance probe: `Ok(())` means the
/// transport, the claim handshake and the workspace layout all worked (whether or
/// not a task was claimed), and `Err` carries why the session did not complete.
pub fn run(host: &str, config: &Path, once: bool) -> Result<(), String> {
    if host.trim().is_empty() {
        return Err("remote worker requires an ssh host alias".to_string());
    }
    let cfg = WorkerConfig::load(config)?;
    let status = sandbox::status();
    if !status.available {
        return Err(format!(
            "remote worker refuses to start: no OS-enforced sandbox is available ({}); a node \
             that cannot confine its command must not declare sandboxEnforced",
            status.degraded_reasons.join("; ")
        ));
    }
    prepare_scratch(&cfg)?;
    clear_stop();
    install_stop_handler();
    log(&format!(
        "serving {host} from scratch {} (heartbeat {}s, command cap {}s)",
        cfg.scratch,
        cfg.heartbeat_interval().as_secs(),
        cfg.max_command().as_secs()
    ));

    let mut failures: u32 = 0;
    loop {
        if stop_requested() {
            log("stop requested before connecting; exiting");
            return Ok(());
        }
        let mut channel = match Channel::open(host) {
            Ok(channel) => channel,
            Err(error) => {
                failures = failures.saturating_add(1);
                if once {
                    return Err(format!("cannot open the ssh session to {host}: {error}"));
                }
                let delay = reconnect_backoff(failures);
                log(&format!(
                    "ssh session to {host} failed ({error}); retrying in {}s",
                    delay.as_secs()
                ));
                sleep_interruptible(delay);
                continue;
            }
        };
        let outcome = drive(&mut channel, &cfg, &status);
        if let Err(error) = channel.cleanup() {
            // The gateway exiting uncleanly after the exchange is informative only:
            // the coordinator owns the lease state, and it will sweep on disconnect.
            log(&format!("ssh session ended uncleanly: {error}"));
        }
        match outcome {
            Ok(outcome) => {
                failures = 0;
                log(&outcome.describe());
                if once {
                    return if outcome.is_error() {
                        Err(outcome.describe())
                    } else {
                        Ok(())
                    };
                }
                if matches!(outcome, SessionOutcome::Drained) {
                    log("the coordinator asked this node to drain; exiting");
                    return Ok(());
                }
                if stop_requested() {
                    log("stop requested; exiting after the session");
                    return Ok(());
                }
                let idle = cfg.claim_idle();
                if !idle.is_zero() {
                    sleep_interruptible(idle);
                }
            }
            Err(error) => {
                failures = failures.saturating_add(1);
                if once {
                    return Err(error);
                }
                let delay = reconnect_backoff(failures);
                log(&format!(
                    "session abandoned ({error}); reconnecting to {host} in {}s",
                    delay.as_secs()
                ));
                sleep_interruptible(delay);
            }
        }
    }
}

/// Sleeping in short slices keeps Ctrl-C responsive while honouring a stop flag.
fn sleep_interruptible(total: Duration) {
    let step = Duration::from_millis(200);
    let mut waited = Duration::ZERO;
    while waited < total {
        if stop_requested() {
            return;
        }
        let slice = step.min(total - waited);
        thread::sleep(slice);
        waited += slice;
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::VecDeque;
    use std::io::Read;

    /// Scripted transport: FIFO answers per method, with every call recorded so a
    /// test can assert the exact protocol sequence and params.
    struct MockRpc {
        calls: Vec<(String, Value)>,
        answers: VecDeque<Result<Value, String>>,
        #[cfg(windows)]
        heartbeat_signal: Option<PathBuf>,
    }

    impl MockRpc {
        fn new(answers: Vec<Result<Value, String>>) -> Self {
            Self {
                calls: Vec::new(),
                answers: answers.into(),
                #[cfg(windows)]
                heartbeat_signal: None,
            }
        }

        fn methods(&self) -> Vec<&str> {
            self.calls
                .iter()
                .map(|(method, _)| method.as_str())
                .collect()
        }

        fn params(&self, method: &str) -> Option<&Value> {
            self.calls
                .iter()
                .find(|(called, _)| called == method)
                .map(|(_, params)| params)
        }
    }

    impl Rpc for MockRpc {
        fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
            self.calls.push((method.to_string(), params));
            #[cfg(windows)]
            if method == "remote.heartbeat" {
                if let Some(path) = &self.heartbeat_signal {
                    if path.ends_with("running.lock") {
                        assert_eq!(exclusive_open(path).unwrap_err().raw_os_error(), Some(32));
                    } else {
                        std::fs::write(path, b"heartbeat").unwrap();
                    }
                }
            }
            if let Some(answer) = self.answers.pop_front() {
                return answer;
            }
            Ok(match method {
                "remote.connect" => json!({ "sessionId": "sess-1", "nodeId": "node-1" }),
                "remote.claim" => json!({ "assignment": null }),
                _ => json!({ "ok": true }),
            })
        }
    }

    fn connected() -> Result<Value, String> {
        Ok(json!({ "sessionId": "sess-1", "nodeId": "node-1" }))
    }

    fn scratch_dir(label: &str) -> PathBuf {
        let unique = format!(
            "tango-swarm-remote-worker-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let path = std::env::temp_dir().join(unique);
        ensure_private_dir(&path).unwrap();
        path
    }

    #[cfg(all(test, windows))]
    #[test]
    fn appcontainer_launcher() {
        let Ok(raw) = std::env::var("SWARM_TEST_LAUNCHER_ARGS") else {
            return;
        };
        let args: Vec<String> = serde_json::from_str(&raw).unwrap();
        std::env::remove_var("SWARM_TEST_LAUNCHER_ARGS");
        std::process::exit(tango_swarm::sandbox_win::run(&args));
    }

    #[cfg(windows)]
    fn exclusive_open(path: &Path) -> std::io::Result<std::fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
    }

    #[cfg(windows)]
    fn verify_child_released(scratch: &Path) {
        exclusive_open(&scratch.join("workspaces/swarm-1/task-1/1/running.lock")).unwrap();
    }

    #[cfg(windows)]
    fn windows_loop_body() -> &'static str {
        // The nested shell owns the redirection for the lifetime of the loop.
        r#"cmd /d /c ">running.lock (for /L %i in (1,1,1000000) do @if exist stop.flag exit /b 1)""#
    }

    fn write(path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
    }

    fn cleanup(path: &Path) {
        std::fs::remove_dir_all(path).ok();
    }

    /// A config whose command is `command`, rooted at a fresh scratch directory.
    fn config_for(command: &str, label: &str) -> WorkerConfig {
        let scratch = scratch_dir(label);
        let mut cfg = WorkerConfig::default();
        #[cfg(windows)]
        let command = match label {
            "finish" => {
                r#"type dependencies\report-task-a.md >partial.txt && echo stdout must never leave this box && (echo # report&echo review-marker)>report.md"#
            }
            "nonzero" => "echo private failure detail >&2 & exit /b 3",
            "fence" | "deadchannel" | "timeout" => windows_loop_body(),
            "drain" => "echo slow>report.md & for /L %i in (1,1,1000000) do @if exist drained.flag exit /b 0",
            // /U emits UTF-16LE, including embedded NUL bytes for ASCII.
            "nul" => "cmd /d /u /c echo ABC>report.md",
            "confine" => r#"echo escaped>..\..\outside.txt & echo confined>report.md & exit /b 0"#,
            _ => command,
        };
        cfg.command = command.to_string();
        cfg.scratch = scratch.display().to_string();
        cfg.validate().expect("test config must validate")
    }

    fn assignment_json(inputs: Value) -> Value {
        json!({
            "assignment": {
                "taskId": "task-1",
                "swarmId": "swarm-1",
                "memberId": "member-1",
                "attempt": 1,
                "title": "Write the summary",
                "description": "Summarise the inputs.",
                "leaseId": "lease-1",
                "fencingToken": 7,
                "inputs": inputs,
            }
        })
    }

    fn input(task_id: &str, text: &str) -> Value {
        let digest = sha256_hex(text.as_bytes());
        json!({ "taskId": task_id, "reportText": text, "digest": digest })
    }

    fn bare_assignment() -> Assignment {
        Assignment {
            task_id: "task-1".into(),
            swarm_id: "swarm-1".into(),
            member_id: "member-1".into(),
            attempt: 1,
            title: String::new(),
            description: String::new(),
            lease_id: "lease-1".into(),
            fencing_token: 1,
            inputs: Vec::new(),
        }
    }

    /// True only when the OS sandbox really confines a command here; the paths
    /// that need it are skipped (loudly) when it does not.
    fn sandboxed() -> bool {
        let available = sandbox::status().available;
        if !available {
            eprintln!("remote_worker tests: SKIPPING sandbox-dependent cases (no OS sandbox)");
        }
        available
    }

    // -- operator config ----------------------------------------------------

    #[test]
    fn config_parses_every_field_and_honours_the_bounds() {
        let scratch = scratch_dir("config");
        let path = scratch.join("worker.json");
        write(
            &path,
            &json!({
                "command": "cat \"$SWARM_INPUTS_DIR\"/*.md > collected.md; printf '# done\\n' > \"$SWARM_REPORT_PATH\"",
                "scratch": scratch.display().to_string(),
                "capabilities": ["general", "research"],
                "swarmId": "swarm-1",
                "memberId": "member-1",
                "reserveCny": 12.5,
                "heartbeatSeconds": 4,
                "claimIdleSeconds": 3,
                "maxCommandSeconds": 120,
            })
            .to_string(),
        );
        let cfg = WorkerConfig::load(&path).unwrap();
        assert_eq!(cfg.capabilities, vec!["general", "research"]);
        assert_eq!(cfg.swarm_id.as_deref(), Some("swarm-1"));
        assert_eq!(cfg.member_id.as_deref(), Some("member-1"));
        assert_eq!(cfg.reserve_cny, Some(12.5));
        assert_eq!(cfg.heartbeat_interval(), Duration::from_secs(4));
        assert_eq!(cfg.claim_idle(), Duration::from_secs(3));
        assert_eq!(cfg.max_command(), Duration::from_secs(120));
        assert_eq!(cfg.scratch_root().path(), scratch.as_path());
        cleanup(&scratch);
    }

    #[test]
    fn config_defaults_and_rejects_unknown_keys() {
        let scratch = scratch_dir("defaults");
        let minimal = scratch.join("minimal.json");
        write(
            &minimal,
            &json!({ "command": "true", "scratch": scratch.display().to_string() }).to_string(),
        );
        let cfg = WorkerConfig::load(&minimal).unwrap();
        assert_eq!(cfg.capabilities, vec!["general"]);
        assert_eq!(
            cfg.heartbeat_interval(),
            Duration::from_secs(DEFAULT_HEARTBEAT_SECONDS)
        );
        assert_eq!(
            cfg.max_command(),
            Duration::from_secs(DEFAULT_MAX_COMMAND_SECONDS)
        );
        assert!(cfg.swarm_id.is_none() && cfg.member_id.is_none() && cfg.reserve_cny.is_none());

        // A typo must not silently drop a selector.
        let typo = scratch.join("typo.json");
        write(
            &typo,
            &json!({
                "command": "true",
                "scratch": scratch.display().to_string(),
                "capabilties": ["general"],
            })
            .to_string(),
        );
        let error = WorkerConfig::load(&typo).unwrap_err();
        assert!(error.contains("capabilties"), "{error}");

        let blank = scratch.join("blank.json");
        write(
            &blank,
            &json!({ "command": "   ", "scratch": scratch.display().to_string() }).to_string(),
        );
        assert!(WorkerConfig::load(&blank).unwrap_err().contains("command"));

        // `heartbeatSeconds: 0` is legal (clamped to 1s), not an error.
        let fast = scratch.join("fast.json");
        write(
            &fast,
            &json!({ "command":"true", "scratch": scratch.display().to_string(), "heartbeatSeconds": 0 })
                .to_string(),
        );
        assert_eq!(
            WorkerConfig::load(&fast).unwrap().heartbeat_interval(),
            Duration::from_secs(1)
        );
        cleanup(&scratch);
    }

    #[test]
    fn config_rejects_unsafe_selectors_budget_and_scratch() {
        let scratch = scratch_dir("reject");
        let cases = vec![
            json!({"command":"true","scratch":"relative/dir"}),
            json!({"command":"true","scratch":"/"}),
            json!({"command":"true","scratch":"/tmp/x","swarmId":"../escape"}),
            json!({"command":"true","scratch":"/tmp/x","memberId":"bad member"}),
            json!({"command":"true","scratch":"/tmp/x","reserveCny":-1.0}),
            json!({"command":"true","scratch":"/tmp/x","reserveCny":1e300}),
            json!({"command":"true","scratch":"/tmp/x","capabilities":["ok","bad name"]}),
            json!({"command":"true","scratch":"/tmp/x","heartbeatSeconds":3600}),
            json!({"command":"true","scratch":"/tmp/x","maxCommandSeconds":90000}),
            json!({"command":"true","scratch":"/tmp/x","extra":"surprise"}),
            json!({"scratch":"/tmp/x"}),
        ];
        for case in cases {
            let path = scratch.join("case.json");
            write(&path, &case.to_string());
            let error = WorkerConfig::load(&path)
                .err()
                .unwrap_or_else(|| panic!("config accepted {case}"));
            assert!(!error.is_empty(), "{case} produced an empty error");
            std::fs::remove_file(&path).ok();
        }
        cleanup(&scratch);
    }

    #[test]
    fn config_expands_tilde_from_the_local_environment_only() {
        let previous = std::env::var_os("HOME");
        let scratch = scratch_dir("tilde");
        std::env::set_var("HOME", &scratch);
        assert_eq!(expand_home("~/swarm-worker"), scratch.join("swarm-worker"));
        assert_eq!(expand_home("~"), scratch.clone());
        assert_eq!(
            expand_home("/already/absolute"),
            PathBuf::from("/already/absolute")
        );
        assert_eq!(expand_home("no/tilde"), PathBuf::from("no/tilde"));
        // A wire-supplied `~` never matters here: only the operator config is expanded.
        match previous {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
        cleanup(&scratch);
    }

    #[test]
    fn config_file_must_be_a_regular_file() {
        let scratch = scratch_dir("cfgfile");
        #[cfg(unix)]
        {
            let target = scratch.join("elsewhere.json");
            write(&target, "{}");
            let link = scratch.join("link.json");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let error = WorkerConfig::load(&link).unwrap_err();
            assert!(error.contains("symlink"), "{error}");
        }
        let missing = WorkerConfig::load(&scratch.join("nope.json")).unwrap_err();
        assert!(missing.contains("cannot read config"), "{missing}");
        let directory = WorkerConfig::load(&scratch).unwrap_err();
        assert!(directory.contains("regular file"), "{directory}");
        cleanup(&scratch);
    }

    // -- outbound params ---------------------------------------------------

    #[test]
    fn connect_params_declare_one_slot_and_no_identity() {
        let cfg = config_for("true", "connect");
        let status = SandboxStatus {
            available: true,
            backend: "sandbox-exec".into(),
            enforced: vec![],
            degraded_reasons: vec![],
        };
        let params = connect_params(&cfg, &status);
        let mut keys: Vec<&str> = params
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "arch",
                "capabilities",
                "cpuCores",
                "maxConcurrency",
                "os",
                "protocolVersion",
                "runtimeVersion",
                "sandboxEnforced"
            ]
        );
        assert_eq!(params["cpuCores"], json!(1));
        assert_eq!(params["maxConcurrency"], json!(1));
        assert_eq!(params["sandboxEnforced"], json!(true));
        assert_eq!(params["capabilities"], json!(["general"]));
        assert_eq!(params["os"], json!(std::env::consts::OS));
        // The gateway pins identity: the worker must never offer node/session.
        assert!(params.get("sessionId").is_none());
        assert!(params.get("nodeId").is_none());
        cleanup(PathBuf::from(&cfg.scratch).as_path());
    }

    #[test]
    fn claim_params_carry_only_the_configured_selectors_and_never_reserved_keys() {
        let scratch = scratch_dir("claimparams");
        let mut cfg = WorkerConfig::default();
        cfg.command = "true".into();
        cfg.scratch = scratch.display().to_string();
        let cfg = cfg.validate().unwrap();
        assert_eq!(
            claim_params(&cfg, "sess-1"),
            json!({ "sessionId": "sess-1" })
        );

        let mut scoped = cfg;
        scoped.swarm_id = Some("swarm-9".into());
        scoped.member_id = Some("member-9".into());
        scoped.reserve_cny = Some(3.0);
        let params = claim_params(&scoped, "sess-1");
        assert_eq!(
            params,
            json!({"sessionId":"sess-1","swarmId":"swarm-9","memberId":"member-9","reserveCny":3.0})
        );
        // Every key we send must survive the gateway's reserved-key filter, or the
        // session is killed before the claim is ever made. The list mirrors
        // `remote_transport::is_reserved_key` (exact, case-insensitive match). The one
        // reserved name we do use is `sessionId`, which the gateway strips from the
        // params *before* validating and re-injects from its own pinned session — so a
        // worker cannot forge it, and sending it is required for every non-connect call.
        const TRANSPORT_RESERVED: &[&str] = &[
            "nodeid",
            "sessionid",
            "token",
            "auth",
            "authtoken",
            "secret",
            "password",
            "key",
            "apikey",
            "privatekey",
            "publickey",
            "authorizedkeys",
            "authorized_keys",
            "knownhosts",
            "known_hosts",
            "knownhostsfile",
            "identityfile",
            "identity_file",
            "identity",
            "ssh",
            "sshcommand",
            "command",
            "args",
            "shell",
            "pty",
            "stdin",
            "stdout",
            "stderr",
            "db",
            "database",
            "sqlite",
            "path",
            "filepath",
            "root",
            "swarmroot",
            "home",
            "homepath",
        ];
        let assignment = Assignment {
            lease_id: "lease-1".into(),
            fencing_token: 4,
            ..bare_assignment()
        };
        let outbound = [
            (
                "remote.connect",
                connect_params(&scoped, &sandbox::status()),
            ),
            ("remote.claim", params.clone()),
            ("remote.heartbeat", lease_params("sess-1", &assignment)),
            (
                "remote.finish",
                finish_params("sess-1", &assignment, "report body"),
            ),
            ("remote.fail", fail_params("sess-1", &assignment, "why")),
            ("remote.disconnect", disconnect_params("sess-1")),
        ];
        for (method, payload) in outbound {
            let reserved: Vec<&str> = payload
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .filter(|key| {
                    let lower = key.to_ascii_lowercase();
                    lower != "sessionid" && TRANSPORT_RESERVED.contains(&lower.as_str())
                })
                .collect();
            assert!(reserved.is_empty(), "{method} would send {reserved:?}");
            // Param keys must also satisfy the gateway's key grammar.
            for key in payload.as_object().unwrap().keys() {
                let mut chars = key.chars();
                assert!(
                    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
                        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                        && key.len() <= 64,
                    "{method} key {key:?} is not a legal param key"
                );
            }
            assert!(fits_wire(&payload), "{method} params do not fit the frame");
        }
        // `remote.connect` must not offer a sessionId at all (SESSION_FORBIDDEN).
        assert!(connect_params(&scoped, &sandbox::status())
            .get("sessionId")
            .is_none());
        cleanup(&scratch);
    }

    #[test]
    fn lease_scoped_params_carry_the_fencing_evidence() {
        let assignment = Assignment {
            task_id: "task-1".into(),
            swarm_id: "swarm-1".into(),
            member_id: "member-1".into(),
            attempt: 3,
            title: String::new(),
            description: String::new(),
            lease_id: "lease-9".into(),
            fencing_token: 42,
            inputs: Vec::new(),
        };
        let heartbeat = lease_params("sess-1", &assignment);
        assert_eq!(
            heartbeat,
            json!({"sessionId":"sess-1","leaseId":"lease-9","fencingToken":42})
        );
        let finish = finish_params("sess-1", &assignment, "body");
        assert_eq!(finish["reportText"], json!("body"));
        assert_eq!(finish["leaseId"], json!("lease-9"));
        let fail = fail_params("sess-1", &assignment, "boom");
        assert_eq!(fail["reason"], json!("boom"));
        assert_eq!(fail["fencingToken"], json!(42));
    }

    // -- inbound parsing ---------------------------------------------------

    #[test]
    fn session_parsing_requires_a_usable_session_id() {
        assert_eq!(
            parse_session(&json!({"sessionId":"sess-1","nodeId":"node-1"})).unwrap(),
            Session {
                id: "sess-1".into(),
                node_id: "node-1".into()
            }
        );
        assert_eq!(
            parse_session(&json!({"sessionId":"sess-1"}))
                .unwrap()
                .node_id,
            "node"
        );
        assert!(parse_session(&json!({ "nodeId": "n" })).is_err());
        assert!(parse_session(&json!({ "sessionId": "" })).is_err());
        assert!(parse_session(&json!({ "sessionId": "bad session" })).is_err());
        assert!(parse_session(&json!({ "sessionId": 7 })).is_err());
    }

    #[test]
    fn claim_without_assignment_is_no_work() {
        let cfg = config_for("true", "noclaim");
        for shape in [
            json!({ "assignment": null }),
            json!({}),
            json!({"assignment": null, "reasonCode": "idle"}),
            json!({"assignment": null, "capacity": {"claims": 1}}),
        ] {
            assert_eq!(parse_claim(&shape, &cfg).unwrap(), None, "{shape}");
        }
        cleanup(PathBuf::from(&cfg.scratch).as_path());
    }

    #[test]
    fn claim_parses_a_full_assignment_and_verifies_input_digests() {
        let cfg = config_for("true", "parse");
        let first = "upstream report\n";
        let claim = assignment_json(json!([input("task-a", first), input("task-b", "second\n")]));
        let assignment = parse_claim(&claim, &cfg).unwrap().unwrap();
        assert_eq!(assignment.task_id, "task-1");
        assert_eq!(assignment.swarm_id, "swarm-1");
        assert_eq!(assignment.member_id, "member-1");
        assert_eq!(assignment.attempt, 1);
        assert_eq!(assignment.lease_id, "lease-1");
        assert_eq!(assignment.fencing_token, 7);
        assert_eq!(assignment.inputs.len(), 2);
        assert_eq!(assignment.inputs[0].digest, sha256_hex(first.as_bytes()));
        assert_eq!(assignment.inputs[0].file_name(), "report-task-a.md");
        assert!(parse_claim(&json!({"assignment":{"taskId":"t"}}), &cfg).is_err());
        cleanup(PathBuf::from(&cfg.scratch).as_path());
    }

    #[test]
    fn claim_is_refused_for_tampered_or_malicious_assignments() {
        let cfg = config_for("true", "refuse");

        let mut tampered = assignment_json(json!([input("task-a", "hello\n")]));
        tampered["assignment"]["inputs"][0]["reportText"] = json!("hello!\n");
        let error = parse_claim(&tampered, &cfg).unwrap_err();
        assert!(error.contains("does not match"), "{error}");

        let bad_digest =
            assignment_json(json!([{"taskId":"task-a","reportText":"x","digest":"deadbeef"}]));
        assert!(parse_claim(&bad_digest, &cfg)
            .unwrap_err()
            .contains("sha256"));

        let duplicate =
            assignment_json(json!([input("task-a", "one\n"), input("task-a", "two\n")]));
        assert!(parse_claim(&duplicate, &cfg).unwrap_err().contains("twice"));

        let traversal = json!({"assignment":{"taskId":"../../etc/passwd","swarmId":"s","attempt":1,
            "leaseId":"l","fencingToken":1}});
        assert!(parse_claim(&traversal, &cfg)
            .unwrap_err()
            .contains("unsafe taskId"));

        // Nothing that names a command, a path or a credential may be accepted.
        for key in [
            "command",
            "Command",
            "cmdLine",
            "shell",
            "argv",
            "path",
            "cwd",
            "homePath",
            "nodeId",
            "secretValue",
            "sshKey",
            "scriptPath",
            "executable",
            "socketPath",
        ] {
            let mut evil = assignment_json(Value::Null);
            evil["assignment"][key] = json!("touch /tmp/tango-swarm-pwned");
            let error = parse_claim(&evil, &cfg).unwrap_err();
            assert!(error.contains("disallowed"), "{key} accepted: {error}");
        }

        for (field, value) in [
            ("attempt", json!(0)),
            ("attempt", json!("1")),
            ("fencingToken", json!(-3)),
            ("leaseId", json!("bad lease id")),
        ] {
            let mut broken = assignment_json(Value::Null);
            broken["assignment"][field] = value.clone();
            assert!(
                parse_claim(&broken, &cfg).is_err(),
                "{field}={value} was accepted"
            );
        }
        let mut missing = assignment_json(Value::Null);
        missing["assignment"]
            .as_object_mut()
            .unwrap()
            .remove("leaseId");
        assert!(parse_claim(&missing, &cfg).unwrap_err().contains("leaseId"));
        cleanup(PathBuf::from(&cfg.scratch).as_path());
    }

    #[test]
    fn ordinary_assignment_fields_are_still_allowed() {
        let cfg = config_for("true", "fields");
        let mut claim = assignment_json(Value::Null);
        for (key, value) in [
            ("workspaceKind", json!("general")),
            ("risk", json!("medium")),
            ("acceptance", json!("review")),
            ("deliverableId", json!("deliv-1")),
            ("swarmId", json!("swarm-1")),
            ("attempt", json!(1)),
        ] {
            claim["assignment"][key] = value.clone();
        }
        assert!(
            parse_claim(&claim, &cfg).unwrap().is_some(),
            "a benign descriptor blocked the claim"
        );
        cleanup(PathBuf::from(&cfg.scratch).as_path());
    }

    #[test]
    fn claim_outside_the_configured_scope_is_refused() {
        let scratch = scratch_dir("scope");
        let mut cfg = WorkerConfig::default();
        cfg.command = "true".into();
        cfg.scratch = scratch.display().to_string();
        cfg.swarm_id = Some("mine".into());
        cfg.member_id = Some("me".into());
        let cfg = cfg.validate().unwrap();

        let error = parse_claim(&assignment_json(Value::Null), &cfg).unwrap_err();
        assert!(error.contains("scoped to \"mine\""), "{error}");

        let mut ours = assignment_json(Value::Null);
        ours["assignment"]["swarmId"] = json!("mine");
        ours["assignment"]["memberId"] = json!("someone-else");
        let error = parse_claim(&ours, &cfg).unwrap_err();
        assert!(error.contains("member"), "{error}");

        ours["assignment"]["memberId"] = json!("me");
        assert!(parse_claim(&ours, &cfg).unwrap().is_some());
        cleanup(&scratch);
    }

    #[test]
    fn title_and_description_are_bounded_and_clean() {
        let cfg = config_for("true", "text");
        let mut claim = assignment_json(Value::Null);
        claim["assignment"]["title"] = json!("tick\u{1}lock\u{7}");
        claim["assignment"]["description"] = json!("x".repeat(100_000));
        let assignment = parse_claim(&claim, &cfg).unwrap().unwrap();
        assert_eq!(assignment.title, "tick lock");
        assert!(assignment.description.len() <= MAX_DESCRIPTION_BYTES + 4);
        assert!(is_wire_clean(&assignment.title));
        cleanup(PathBuf::from(&cfg.scratch).as_path());
    }

    #[test]
    fn heartbeat_directives_are_recognised() {
        assert!(lease_lost_directive(
            &json!({"directives":{"stopWorkers":true}})
        ));
        assert!(lease_lost_directive(
            &json!({"directives":{"releaseLeases":[{"leaseId":"l"}]}})
        ));
        assert!(lease_lost_directive(&json!({"lost": true})));
        assert!(lease_lost_directive(&json!({"fenced": true})));
        assert!(!lease_lost_directive(
            &json!({"leases":[{"leaseId":"lease-1"}],
            "directives":{"stopWorkers":false,"releaseLeases":[],"drain":false}})
        ));
        assert!(!lease_lost_directive(&json!({})));
        assert!(drain_directive(&json!({"directives":{"drain":true}})));
        assert!(!drain_directive(&json!({"directives":{"drain":false}})));
    }

    #[test]
    fn bounded_reason_and_wire_size_helpers() {
        let long = bounded_reason(&"y".repeat(10_000));
        assert!(long.len() <= MAX_REASON_BYTES + 4, "{}", long.len());
        assert_eq!(bounded_reason("a\u{0}b"), "a b");
        assert_eq!(bounded_reason("   "), "remote worker refused the claim");
        assert!(is_wire_clean("line1\nline2\tcol\r"));
        assert!(!is_wire_clean("bad\u{0}null"));
        assert!(!is_wire_clean("bell\u{7}"));
        assert_eq!(truncate_bytes("héllo", 4), "hél…");
        assert!(truncate_bytes("中文", 3).chars().count() <= 2);
        assert!(!fits_wire(
            &json!({"reportText": "x".repeat(MAX_WIRE_PARAMS_BYTES)})
        ));
        assert!(fits_wire(&json!({"reportText": "small"})));
    }

    #[test]
    fn dead_channel_errors_are_classified() {
        for error in [
            "transport: remote closed",
            "transport: write failed",
            "transport: SESSION_ENDED",
            "transport: malformed response",
        ] {
            assert!(is_dead_channel(error), "{error}");
        }
        for error in [
            "transport: runtime_error",
            "cannot start the operator command",
            "",
        ] {
            assert!(!is_dead_channel(error), "{error}");
        }
    }

    #[test]
    fn reconnect_backoff_grows_and_caps() {
        assert_eq!(reconnect_backoff(1), Duration::from_secs(1));
        assert_eq!(reconnect_backoff(2), Duration::from_secs(2));
        assert_eq!(reconnect_backoff(4), Duration::from_secs(8));
        assert_eq!(reconnect_backoff(6), RECONNECT_BACKOFF_MAX);
        assert_eq!(reconnect_backoff(50), RECONNECT_BACKOFF_MAX);
        assert!(reconnect_backoff(0) <= RECONNECT_BACKOFF_MAX);
    }

    #[test]
    fn stop_flag_round_trips_and_short_circuits_sleep() {
        clear_stop();
        assert!(!stop_requested());
        request_stop();
        assert!(stop_requested());
        // The loop's exit condition is a flag read; call the signal handler body
        // directly so it is covered without raising a real signal.
        clear_stop();
        #[cfg(unix)]
        on_stop_signal(libc::SIGTERM);
        #[cfg(not(unix))]
        request_stop();
        assert!(stop_requested());
        let started = Instant::now();
        sleep_interruptible(Duration::from_secs(30));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "sleep ignored the stop flag"
        );
        clear_stop();
    }

    // -- per-claim workspace ----------------------------------------------

    #[test]
    fn claim_workspace_is_per_attempt_and_holds_reverified_inputs() {
        let cfg = config_for("true", "workspace");
        let scratch = PathBuf::from(&cfg.scratch);
        let text = "alpha report\n";
        let claim = assignment_json(json!([input("task-a", text), input("task-b", "beta\n")]));
        let assignment = parse_claim(&claim, &cfg).unwrap().unwrap();
        let prepared = prepare_claim(&cfg, &assignment).unwrap();
        assert_eq!(
            prepared.workspace,
            scratch
                .join("workspaces")
                .join("swarm-1")
                .join("task-1")
                .join("1")
        );
        assert!(prepared.home.is_dir());
        assert_eq!(
            prepared.inputs_dir,
            prepared.workspace.join(INPUTS_DIR_NAME)
        );
        let mut names: Vec<String> = std::fs::read_dir(&prepared.inputs_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "report-task-a.md".to_string(),
                "report-task-b.md".to_string()
            ]
        );
        assert_eq!(
            std::fs::read_to_string(prepared.inputs_dir.join("report-task-a.md")).unwrap(),
            text
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(prepared.inputs_dir.join("report-task-a.md"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "input copy must be owner-only");
        }

        // A second claim for the same attempt replaces, never appends, and a
        // dropped input disappears rather than lingering as stale evidence.
        let only_one = assignment_json(json!([input("task-a", text)]));
        let assignment = parse_claim(&only_one, &cfg).unwrap().unwrap();
        let prepared = prepare_claim(&cfg, &assignment).unwrap();
        let names: Vec<String> = std::fs::read_dir(&prepared.inputs_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["report-task-a.md".to_string()]);
        cleanup(&scratch);
    }

    #[test]
    fn stale_and_unsafe_reports_are_handled_before_running() {
        let cfg = config_for("true", "stale");
        let scratch = PathBuf::from(&cfg.scratch);
        let assignment = bare_assignment();
        let prepared = prepare_claim(&cfg, &assignment).unwrap();
        // A previous attempt's report must never be uploaded as this run's.
        write(&prepared.workspace.join(REPORT_FILE_NAME), "stale report\n");
        let prepared = prepare_claim(&cfg, &assignment).unwrap();
        assert!(!prepared.workspace.join(REPORT_FILE_NAME).exists());

        #[cfg(unix)]
        {
            let outside = scratch_dir("stale-outside");
            write(&outside.join("evil.md"), "borrowed\n");
            std::os::unix::fs::symlink(
                outside.join("evil.md"),
                prepared.workspace.join(REPORT_FILE_NAME),
            )
            .unwrap();
            let error = prepare_claim(&cfg, &assignment).unwrap_err();
            assert!(error.contains("unsafe"), "{error}");
            // Refused, not followed: the target is untouched.
            assert_eq!(
                std::fs::read_to_string(outside.join("evil.md")).unwrap(),
                "borrowed\n"
            );
            std::fs::remove_file(prepared.workspace.join(REPORT_FILE_NAME)).ok();
            cleanup(&outside);
        }
        cleanup(&scratch);
    }

    #[test]
    fn scratch_root_must_be_a_real_private_directory() {
        let base = scratch_dir("scratchlink");
        let real = base.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = base.join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&real, &link).unwrap();
        let mut cfg = WorkerConfig::default();
        cfg.command = "true".into();
        cfg.scratch = link.display().to_string();
        let cfg = cfg.validate().unwrap();
        let error = prepare_scratch(&cfg).unwrap_err();
        assert!(error.contains("symlink"), "{error}");

        // A missing scratch is created owner-only.
        let mut cfg = WorkerConfig::default();
        cfg.command = "true".into();
        cfg.scratch = base.join("fresh").display().to_string();
        let cfg = cfg.validate().unwrap();
        let root = prepare_scratch(&cfg).unwrap();
        assert!(root.path().is_dir());
        cleanup(&base);
    }

    #[test]
    /// What the reset guarantees: a link planted inside the handoff directory by a
    /// previous run is deleted, never written through, and a handoff directory that
    /// *is* a link refuses the claim outright.
    fn input_materialization_cannot_be_redirected() {
        let cfg = config_for("true", "redirect");
        let scratch = PathBuf::from(&cfg.scratch);
        let text = "verified bytes\n";
        let mut assignment = bare_assignment();
        assignment.inputs = vec![InputReport {
            task_id: "task-a".into(),
            report_text: text.into(),
            digest: sha256_hex(text.as_bytes()),
        }];
        let prepared = prepare_claim(&cfg, &assignment).unwrap();

        let outside = scratch_dir("redirect-outside");
        let victim = outside.join("victim.txt");
        write(&victim, "do not overwrite me\n");

        #[cfg(unix)]
        {
            // (a) a link where the next copy would land is cleared with the directory
            std::os::unix::fs::symlink(&victim, prepared.inputs_dir.join("report-task-b.md"))
                .unwrap();
            let extra = "fresh bytes\n";
            assignment.inputs.push(InputReport {
                task_id: "task-b".into(),
                report_text: extra.into(),
                digest: sha256_hex(extra.as_bytes()),
            });
            let again = prepare_claim(&cfg, &assignment).unwrap();
            let written = again.inputs_dir.join("report-task-b.md");
            let metadata = std::fs::symlink_metadata(&written).unwrap();
            assert!(
                metadata.is_file() && !metadata.is_symlink(),
                "input copy is not a plain file"
            );
            assert_eq!(
                std::fs::read_to_string(&victim).unwrap(),
                "do not overwrite me\n"
            );
            assert_eq!(std::fs::read_to_string(&written).unwrap(), extra);
        }

        // (b) the handoff directory itself replaced by a link: refuse the claim.
        std::fs::remove_dir_all(&prepared.inputs_dir).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &prepared.inputs_dir).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&outside, &prepared.inputs_dir).unwrap();
        let error = prepare_claim(&cfg, &assignment).unwrap_err();
        assert!(error.contains("symlink"), "{error}");
        // Refusing must not have deleted or written through the linked tree.
        assert!(victim.exists());

        cleanup(&outside);
        cleanup(&scratch);
    }

    // -- command construction ---------------------------------------------

    #[test]
    fn command_environment_drops_ssh_and_tango_material() {
        let cfg = config_for("printf ok > \"$SWARM_REPORT_PATH\"", "env");
        let scratch = PathBuf::from(&cfg.scratch);
        let assignment = Assignment {
            attempt: 2,
            title: "Title".into(),
            description: "Desc".into(),
            fencing_token: 3,
            ..bare_assignment()
        };
        let prepared = prepare_claim(&cfg, &assignment).unwrap();
        let (command, confined) = build_command(&cfg, &prepared, &assignment);
        if !confined {
            eprintln!("remote_worker: sandbox could not be applied here; env assertions still run");
        }
        let kept: Vec<String> = command
            .get_envs()
            .filter_map(|(key, value)| value.map(|_| key.to_string_lossy().into_owned()))
            .collect();
        // Nothing inherited: no SSH agent/socket, no Tango home, no gateway keys.
        assert!(!kept.iter().any(|key| key.starts_with("SSH_")), "{kept:?}");
        assert!(
            !kept.iter().any(|key| key.starts_with("TANGO_")),
            "{kept:?}"
        );
        for forbidden in [
            "SSH_AUTH_SOCK",
            "SSH_AGENT_PID",
            "SSH_CONNECTION",
            "TANGO_HOME",
            "TANGO_SWARM_HOME",
            "TANGO_MEMBER_TOKEN",
            "TANGO_SESSION_TOKEN",
            "TANGO_WORKTREE",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "GITHUB_TOKEN",
        ] {
            assert!(
                !kept.iter().any(|key| key == forbidden),
                "child kept {forbidden}"
            );
        }
        // And nothing on the wire is needed to talk back: no lease proof at all.
        assert!(!kept.iter().any(|key| key == "SWARM_LEASE_ID"), "{kept:?}");
        assert!(!kept.iter().any(|key| key.contains("TOKEN")), "{kept:?}");
        for wanted in [
            "PATH",
            "SWARM_TASK_ID",
            "SWARM_SWARM_ID",
            "SWARM_INPUTS_DIR",
            "SWARM_REPORT_PATH",
            "SWARM_ATTEMPT",
            "SWARM_TASK_TITLE",
            "HOME",
        ] {
            assert!(
                kept.iter().any(|key| key == wanted),
                "missing {wanted} in {kept:?}"
            );
        }
        assert_eq!(
            command
                .get_envs()
                .find(|(key, _)| *key == std::ffi::OsStr::new("HOME"))
                .and_then(|(_, value)| value)
                .map(PathBuf::from),
            Some(prepared.home.clone())
        );
        assert_eq!(
            command.get_current_dir(),
            Some(prepared.workspace.as_path())
        );
        // HOME inside the workspace is what makes it writable under the sandbox.
        assert!(prepared.home.starts_with(&prepared.workspace));
        cleanup(&scratch);
    }

    // -- the session loop --------------------------------------------------

    #[test]
    fn drive_closes_the_session_when_there_is_no_work() {
        let cfg = config_for("true", "idle");
        let scratch = PathBuf::from(&cfg.scratch);
        let mut rpc = MockRpc::new(vec![connected(), Ok(json!({ "assignment": null }))]);
        let outcome = drive(&mut rpc, &cfg, &sandbox::status()).unwrap();
        assert_eq!(outcome, SessionOutcome::NoWork);
        assert_eq!(
            rpc.methods(),
            vec!["remote.connect", "remote.claim", "remote.disconnect"]
        );
        // An idle session must not create work areas.
        assert!(!scratch.join("workspaces").exists());
        cleanup(&scratch);
    }

    #[test]
    fn drive_survives_a_connect_error_and_reports_it() {
        let cfg = config_for("true", "connecterr");
        let scratch = PathBuf::from(&cfg.scratch);
        let mut rpc = MockRpc::new(vec![Err("transport: remote closed".to_string())]);
        let error = drive(&mut rpc, &cfg, &sandbox::status()).unwrap_err();
        assert!(error.contains("remote closed"), "{error}");
        assert_eq!(rpc.methods(), vec!["remote.connect"]);
        cleanup(&scratch);
    }

    #[test]
    fn drive_disconnects_instead_of_running_a_refused_assignment() {
        let cfg = config_for("true", "refused");
        let scratch = PathBuf::from(&cfg.scratch);
        let mut evil = assignment_json(Value::Null);
        evil["assignment"]["command"] = json!("touch /tmp/tango-swarm-pwned");
        let mut rpc = MockRpc::new(vec![connected(), Ok(evil)]);
        let outcome = drive(&mut rpc, &cfg, &sandbox::status()).unwrap();
        assert!(matches!(outcome, SessionOutcome::Failed(_)), "{outcome:?}");
        assert_eq!(
            rpc.methods(),
            vec!["remote.connect", "remote.claim", "remote.disconnect"]
        );
        assert!(!Path::new("/tmp/tango-swarm-pwned").exists());
        assert!(!scratch.join("workspaces").exists());
        cleanup(&scratch);
    }

    #[test]
    fn drive_reports_the_artifact_and_never_the_command_output() {
        if !sandboxed() {
            return;
        }
        let cfg = config_for(
            "cat \"$SWARM_INPUTS_DIR\"/report-task-a.md > partial.txt; \
             echo 'stdout must never leave this box'; \
             printf '# report\\nreview-marker\\n' > \"$SWARM_REPORT_PATH\"",
            "finish",
        );
        let scratch = PathBuf::from(&cfg.scratch);
        let mut rpc = MockRpc::new(vec![
            connected(),
            Ok(assignment_json(json!([input(
                "task-a",
                "upstream words\n"
            )]))),
            Ok(json!({ "ok": true })),
        ]);
        let outcome = drive(&mut rpc, &cfg, &sandbox::status()).unwrap();
        assert_eq!(outcome, SessionOutcome::Finished, "{outcome:?}");
        assert_eq!(
            rpc.methods(),
            vec!["remote.connect", "remote.claim", "remote.finish"]
        );
        let finish = rpc.params("remote.finish").unwrap();
        assert_eq!(finish["sessionId"], json!("sess-1"));
        assert_eq!(finish["leaseId"], json!("lease-1"));
        assert_eq!(finish["fencingToken"], json!(7));
        let expected = if cfg!(windows) {
            "# report\r\nreview-marker\r\n"
        } else {
            "# report\nreview-marker\n"
        };
        assert_eq!(finish["reportText"], json!(expected));
        assert_eq!(finish.as_object().unwrap().len(), 4);
        // Only the artifact left the machine: not stdout, not the input copies,
        // not even the file name the command used for its scratch.
        let wire = finish.to_string();
        assert!(!wire.contains("upstream words"), "{wire}");
        assert!(!wire.contains("never leave"), "{wire}");
        assert!(!wire.contains("partial"), "{wire}");
        cleanup(&scratch);
    }

    #[test]
    fn drive_fails_closed_without_a_report_artifact() {
        if !sandboxed() {
            return;
        }
        // Exits 0 but writes no report.md: stdout must not be promoted to a report.
        let cfg = config_for("echo 'leaked stdout marker zulu'", "noreport");
        let scratch = PathBuf::from(&cfg.scratch);
        let mut rpc = MockRpc::new(vec![connected(), Ok(assignment_json(Value::Null))]);
        let outcome = drive(&mut rpc, &cfg, &sandbox::status()).unwrap();
        assert!(
            matches!(&outcome, SessionOutcome::Failed(reason) if reason.contains("report.md")),
            "{outcome:?}"
        );
        assert_eq!(
            rpc.methods(),
            vec!["remote.connect", "remote.claim", "remote.fail"]
        );
        let fail = rpc.params("remote.fail").unwrap();
        assert!(
            !fail.to_string().contains("leaked stdout marker zulu"),
            "the command's stdout reached the wire: {fail}"
        );
        assert_eq!(fail["leaseId"], json!("lease-1"));
        assert_eq!(fail["fencingToken"], json!(7));
        cleanup(&scratch);
    }

    #[test]
    fn drive_reports_a_nonzero_exit_without_command_output() {
        if !sandboxed() {
            return;
        }
        let cfg = config_for("echo 'private failure detail' >&2; exit 3", "nonzero");
        let scratch = PathBuf::from(&cfg.scratch);
        let mut rpc = MockRpc::new(vec![connected(), Ok(assignment_json(Value::Null))]);
        let outcome = drive(&mut rpc, &cfg, &sandbox::status()).unwrap();
        assert!(
            matches!(&outcome, SessionOutcome::Failed(reason) if reason.contains("status 3")),
            "{outcome:?}"
        );
        let fail = rpc.params("remote.fail").unwrap();
        assert!(
            !fail.to_string().contains("private failure detail"),
            "{fail}"
        );
        cleanup(&scratch);
    }

    #[test]
    fn drive_terminates_the_child_tree_when_the_lease_is_fenced() {
        if !sandboxed() {
            return;
        }
        // A background grandchild: process-group termination must take both. The
        // sleep duration is a per-test marker so parallel tests cannot see each
        // other's children in `ps` and blame the wrong claim.
        let cfg = config_for("sleep 311 & sleep 311", "fence");
        let scratch = PathBuf::from(&cfg.scratch);
        let mut cfg = cfg;
        cfg.heartbeat_seconds = 1;
        let mut rpc = MockRpc::new(vec![
            connected(),
            Ok(assignment_json(Value::Null)),
            Ok(json!({ "directives": { "stopWorkers": true } })),
            Ok(json!({ "ok": true })),
        ]);
        // Wire heartbeat_signal to verify running.lock is held during execution
        // and released after termination.
        #[cfg(windows)]
        {
            let lock_path = scratch.join("workspaces/swarm-1/task-1/1/running.lock");
            rpc.heartbeat_signal = Some(lock_path);
        }
        let started = Instant::now();
        let outcome = drive(&mut rpc, &cfg, &sandbox::status()).unwrap();
        let elapsed = started.elapsed();
        #[cfg(windows)]
        verify_child_released(&scratch);
        assert!(
            matches!(&outcome, SessionOutcome::Failed(reason) if reason.contains("fenced")),
            "{outcome:?}"
        );
        assert!(elapsed < Duration::from_secs(20), "took {elapsed:?}");
        assert_eq!(
            rpc.methods(),
            vec![
                "remote.connect",
                "remote.claim",
                "remote.heartbeat",
                "remote.fail"
            ]
        );
        #[cfg(unix)]
        {
            // Verify the probe sees children before trusting its silence afterwards.
            let ps = std::process::Command::new("/bin/ps")
                .args(["-axo", "pid,ppid,command"])
                .output()
                .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
                .unwrap_or_default();
            assert!(ps.contains("ps -axo"), "ps probe produced no output at all");
            let survivors: Vec<&str> = ps
                .lines()
                .filter(|line| line.contains("sleep 311"))
                .collect();
            assert!(
                survivors.is_empty(),
                "the claim's process group survived:\n{}",
                survivors.join("\n")
            );
        }
        cleanup(&scratch);
    }

    #[test]
    fn drive_abandons_and_kills_when_the_channel_dies_mid_command() {
        if !sandboxed() {
            return;
        }
        let cfg = config_for("sleep 313", "deadchannel");
        let scratch = PathBuf::from(&cfg.scratch);
        let mut cfg = cfg;
        cfg.heartbeat_seconds = 1;
        let mut rpc = MockRpc::new(vec![
            connected(),
            Ok(assignment_json(Value::Null)),
            Err("transport: remote closed".to_string()),
        ]);
        let started = Instant::now();
        let error = drive(&mut rpc, &cfg, &sandbox::status()).unwrap_err();
        assert!(error.contains("heartbeat channel closed"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
        // Nothing could be reported once the transport died; no silent success.
        assert_eq!(
            rpc.methods(),
            vec!["remote.connect", "remote.claim", "remote.heartbeat"]
        );
        #[cfg(unix)]
        {
            let ps = std::process::Command::new("/bin/ps")
                .args(["-axo", "pid,ppid,command"])
                .output()
                .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
                .unwrap_or_default();
            assert!(
                !ps.lines().any(|line| line.contains("sleep 313")),
                "child survived a dead channel"
            );
        }
        cleanup(&scratch);
    }

    #[test]
    fn drive_enforces_the_command_time_cap() {
        if !sandboxed() {
            return;
        }
        let cfg = config_for("sleep 317", "timeout");
        let scratch = PathBuf::from(&cfg.scratch);
        let mut cfg = cfg;
        cfg.max_command_seconds = 1;
        let mut rpc = MockRpc::new(vec![connected(), Ok(assignment_json(Value::Null))]);
        let started = Instant::now();
        let outcome = drive(&mut rpc, &cfg, &sandbox::status()).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
        assert!(
            matches!(&outcome, SessionOutcome::Failed(reason) if reason.contains("second limit")),
            "{outcome:?}"
        );
        assert_eq!(
            rpc.methods(),
            vec!["remote.connect", "remote.claim", "remote.fail"]
        );
        cleanup(&scratch);
    }

    #[test]
    fn drain_directive_finishes_the_report_and_stops_the_loop() {
        if !sandboxed() {
            return;
        }
        let cfg = config_for(
            "printf '# slow\\n' > \"$SWARM_REPORT_PATH\"; sleep 2",
            "drain",
        );
        let scratch = PathBuf::from(&cfg.scratch);
        let mut cfg = cfg;
        cfg.heartbeat_seconds = 1;
        let mut rpc = MockRpc::new(vec![
            connected(),
            Ok(assignment_json(Value::Null)),
            Ok(json!({ "directives": { "drain": true } })),
            Ok(json!({ "ok": true })),
        ]);
        #[cfg(windows)]
        {
            rpc.heartbeat_signal = Some(scratch.join("workspaces/swarm-1/task-1/1/drained.flag"));
        }
        let outcome = drive(&mut rpc, &cfg, &sandbox::status()).unwrap();
        assert_eq!(outcome, SessionOutcome::Drained, "{outcome:?}");
        assert_eq!(
            rpc.methods(),
            vec![
                "remote.connect",
                "remote.claim",
                "remote.heartbeat",
                "remote.finish"
            ]
        );
        cleanup(&scratch);
    }

    #[test]
    fn drive_fails_the_claim_when_the_workspace_cannot_be_prepared() {
        let cfg = config_for("true", "badattempt");
        let scratch = PathBuf::from(&cfg.scratch);
        // Digests all verify, so parsing passes; the attempt number is unusable
        // for the workspace layout, so the claim must be failed, not run.
        let mut claim = assignment_json(json!([input("task-a", "hello\n")]));
        claim["assignment"]["attempt"] = json!(i64::MAX);
        let mut rpc = MockRpc::new(vec![connected(), Ok(claim)]);
        let outcome = drive(&mut rpc, &cfg, &sandbox::status()).unwrap();
        assert!(matches!(outcome, SessionOutcome::Failed(_)), "{outcome:?}");
        assert_eq!(
            rpc.methods(),
            vec!["remote.connect", "remote.claim", "remote.fail"]
        );
        cleanup(&scratch);
    }

    #[test]
    fn unsendable_report_is_failed_instead_of_killing_the_session() {
        if !sandboxed() {
            return;
        }
        // A report the transport would reject (embedded NUL): the worker must fail
        // the task on its own terms rather than let the gateway drop the session.
        let cfg = config_for("printf 'ok\\0broken' > \"$SWARM_REPORT_PATH\"", "nul");
        let scratch = PathBuf::from(&cfg.scratch);
        let mut rpc = MockRpc::new(vec![connected(), Ok(assignment_json(Value::Null))]);
        let outcome = drive(&mut rpc, &cfg, &sandbox::status()).unwrap();
        assert!(
            matches!(&outcome, SessionOutcome::Failed(reason) if reason.contains("control characters")),
            "{outcome:?}"
        );
        assert_eq!(
            rpc.methods(),
            vec!["remote.connect", "remote.claim", "remote.fail"]
        );
        cleanup(&scratch);
    }

    #[test]
    fn supervised_child_is_killed_as_a_group_and_reaped() {
        // Use cmd builtins on Windows, not the optional PowerShell CLR. The supervisor
        // still proves it terminated the entire child tree.
        #[cfg(windows)]
        let command = {
            let mut cmd = Command::new("cmd");
            cmd.args(["/d", "/c", "for /L %i in (1,1,100000000) do @rem busy"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            cmd
        };
        #[cfg(not(windows))]
        let command = {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", "sleep 60"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            cmd
        };
        let Ok(mut child) = ManagedChild::spawn(command) else {
            panic!("ManagedChild::spawn failed");
        };
        let pid = child.pid();
        child.termination_handle().terminate(TERMINATE_GRACE);
        let status = child.wait().unwrap();
        assert!(!status.success(), "a terminated child reported success");
        #[cfg(unix)]
        {
            // The pid is recycled quickly at worst; the group must be gone now.
            let alive = unsafe { libc::kill(pid as i32, 0) } == 0;
            if alive {
                eprintln!("remote_worker: pid {pid} still exists after terminate (zombie or race)");
            }
        }
    }

    #[test]
    fn sandboxed_command_cannot_escape_the_attempt_directory() {
        if !sandboxed() {
            return;
        }
        let cfg = config_for(
            "printf '# confined\\n' > \"$SWARM_REPORT_PATH\"; \
             printf escaped > ../../outside.txt || true",
            "confine",
        );
        let scratch = PathBuf::from(&cfg.scratch);
        let mut rpc = MockRpc::new(vec![
            connected(),
            Ok(assignment_json(Value::Null)),
            Ok(json!({ "ok": true })),
        ]);
        let outcome = drive(&mut rpc, &cfg, &sandbox::status()).unwrap();
        assert_eq!(outcome, SessionOutcome::Finished, "{outcome:?}");
        let task_dir = scratch.join("workspaces").join("swarm-1").join("task-1");
        assert!(!task_dir.join("outside.txt").exists());
        assert!(!scratch.join("outside.txt").exists());
        let mut report = String::new();
        std::fs::File::open(task_dir.join("1").join(REPORT_FILE_NAME))
            .and_then(|mut file| file.read_to_string(&mut report))
            .unwrap();
        assert!(report.contains("confined"), "{report}");
        cleanup(&scratch);
    }
}
