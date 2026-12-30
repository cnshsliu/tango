//! Phase 3 remote nodes: registration, admission allowlist, capacity and budget
//! reservations, claims, heartbeats and disconnect recovery.
//!
//! # Trust model
//!
//! The Runtime is the only authority over node state. Nothing in this module
//! takes a node's word for anything security-relevant:
//!
//! * `remote_nodes.status`, `last_seen_ms` and the gateway session binding are
//!   written only by the code that owns the authenticated transport channel (the
//!   RPC adapter in `remote_transport`: an outbound OpenSSH connection to a
//!   per-node forced command, `StrictHostKeyChecking=yes` against a pinned
//!   `known_hosts`) and by the Engine's recovery sweep. A node message can never
//!   set a status, a capability, a budget or a session generation.
//! * The node-facing protocol is exactly the six methods the transport adapter
//!   allowlists (`remote.connect`, `remote.claim`, `remote.heartbeat`,
//!   `remote.finish`, `remote.fail`, `remote.disconnect` — see
//!   `remote_transport::ALLOWED_METHODS`, mirrored by
//!   [`NODE_FACING_METHODS`] and checked in the test suite). The gateway injects
//!   the trusted `nodeId` from its forced-command argv and pins the `sessionId`
//!   the Runtime minted at connect; [`channel_evidence`] turns that pair into the
//!   authority these handlers act on. A node cannot forge either value: an
//!   unadmitted `nodeId` registers as nothing, and a session id is random,
//!   single-use and rotated on every `remote.connect`.
//! * Registration is refused unless the pinned identity was admitted beforehand
//!   ([`admit_node`]), and every declared capability, grant and capacity is
//!   clamped to that ceiling — re-checked at claim time too, so tightening an
//!   admission bites without waiting for a re-registration.
//! * A node gets no local authority: no SQLite path, no runtime socket, no auth
//!   token and no absolute filesystem path ever crosses this boundary
//!   ([`validate_node_request`]). Remote claims are limited to
//!   `workspace_kind='general'` tasks (runtime-managed workspaces, content
//!   addressed reports); Git worktree work stays on the coordinator.
//!
//! # Concurrency
//!
//! Every mutation runs inside the caller's `BEGIN IMMEDIATE` transaction, i.e. on
//! the Engine's single writer connection, exactly like `collab`. A remote claim
//! therefore cannot race local dispatch: they are serialized by the writer lock,
//! `task_leases_one_active` guarantees at most one active lease per task, and
//! `remote_reservations UNIQUE(lease_id)` guarantees one capacity hold per lease.
//! Members bound to a node are excluded from the local scheduler (the
//! `node_id IS NULL` dispatch hook in docs/swarm-remote-scheduler.md), so one
//! task is never worked by a local and a remote worker at the same time.
//!
//! # Recovery
//!
//! [`release_node_leases`] is the single recovery primitive: it revokes leases,
//! frees reservations, closes the attempt row, returns tasks to the coordinator's
//! queue (`rework`, or `paused` when attempts are exhausted) and then calls the
//! normal `collab` scheduler for reassignment. It runs on a gateway-reported
//! disconnect, on a session-generation bump (the reconnect itself proves the old
//! session's processes are gone), from [`sweep_remote_nodes`] on timeout, on
//! admission revocation and from [`invalidate_gateway_sessions`] at boot.

use std::collections::BTreeSet;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Map, Value};

use crate::collab::runtime_lease_epoch;
use crate::events::NewEvent;
use crate::protocol::{ErrorCode, RpcError};
use crate::util::uuid_v4;

// ---------------------------------------------------------------------------
// Tunables
// ---------------------------------------------------------------------------

/// Default lifetime of a remote claim, extended by `node.renew`.
pub const DEFAULT_NODE_LEASE_TTL_MS: i64 = 45_000;
/// Upper bound accepted for a node's lease TTL.
pub const MAX_NODE_LEASE_TTL_MS: i64 = 3_600_000;
/// Default gateway-silence window after which the sweep marks a node stale.
pub const DEFAULT_NODE_TIMEOUT_MS: i64 = 90_000;
/// Upper bound accepted for a node's timeout.
pub const MAX_NODE_TIMEOUT_MS: i64 = 86_400_000;
/// Multiple of `timeout_ms` of silence after which a stale node is demoted to
/// `offline` by the sweep (still without force-closing writers, which needs a
/// gateway confirmation).
pub const NODE_OFFLINE_AFTER_TIMEOUTS: i64 = 4;
/// Tasks examined per claim attempt (bounded scan, scheduler preference order).
pub const MAX_CLAIM_TASK_SCAN: i64 = 32;
/// Ceiling on one node's declared slots.
pub const MAX_NODE_CONCURRENCY: i64 = 64;
/// Largest accepted identity / session / label string.
pub const MAX_LABEL_LEN: usize = 256;
/// Largest accepted JSON string in a node-facing request.
pub const MAX_NODE_STRING_LEN: usize = 2_048;
/// Deepest object graph walked by [`validate_node_request`].
pub const MAX_NODE_PARAM_DEPTH: usize = 4;
/// Key under which the adapter injects its verified channel evidence.
pub const EVIDENCE_KEY: &str = "gatewayEvidence";

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::invalid_request(message)
}

fn conflict(message: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::Conflict, message)
}

fn not_found(message: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::NotFound, message)
}

fn forbidden(message: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::Forbidden, message)
}

fn internal(error: impl std::fmt::Display) -> RpcError {
    RpcError::new(ErrorCode::Internal, format!("remote error: {error}"))
}

fn tx_err(error: rusqlite::Error) -> RpcError {
    internal(error)
}

// ---------------------------------------------------------------------------
// Param helpers (same shapes as collab/delivery so wiring is uniform)
// ---------------------------------------------------------------------------

fn obj(params: &Value) -> Result<&Map<String, Value>, RpcError> {
    params
        .as_object()
        .ok_or_else(|| invalid("params must be an object"))
}

fn req_str<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, RpcError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("{key} must be a non-empty string")))
}

fn opt_str<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn opt_i64(object: &Map<String, Value>, key: &str, default: i64) -> Result<i64, RpcError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_i64()
            .ok_or_else(|| invalid(format!("{key} must be an integer"))),
    }
}

fn opt_f64(object: &Map<String, Value>, key: &str, default: f64) -> Result<f64, RpcError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .ok_or_else(|| invalid(format!("{key} must be a non-negative number"))),
    }
}

fn opt_bool(object: &Map<String, Value>, key: &str, default: bool) -> Result<bool, RpcError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_bool()
            .ok_or_else(|| invalid(format!("{key} must be a boolean"))),
    }
}

/// Parses a bounded list of short tokens (capabilities, grants).
fn string_list(object: &Map<String, Value>, key: &str) -> Result<Vec<String>, RpcError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            if items.len() > 128 {
                return Err(invalid(format!("{key} must have at most 128 entries")));
            }
            let mut out: Vec<String> = Vec::with_capacity(items.len());
            for item in items {
                let raw = item
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| invalid(format!("{key} entries must be non-empty strings")))?;
                let value = raw.trim();
                if value.len() > MAX_NODE_STRING_LEN || value.chars().any(char::is_control) {
                    return Err(invalid(format!("{key} entry is not a printable token")));
                }
                if !out.iter().any(|seen: &String| seen == value) {
                    out.push(value.to_string());
                }
            }
            Ok(out)
        }
        Some(_) => Err(invalid(format!("{key} must be an array of strings"))),
    }
}

fn json_array(list: &[String]) -> String {
    serde_json::to_string(list).unwrap_or_else(|_| "[]".to_string())
}

fn parse_list(raw: &str) -> Vec<String> {
    serde_json::from_str(raw).unwrap_or_default()
}

fn bounded_label(object: &Map<String, Value>, key: &str) -> Result<String, RpcError> {
    let raw = opt_str(object, key).unwrap_or("");
    if raw.len() > MAX_LABEL_LEN || raw.chars().any(char::is_control) {
        return Err(invalid(format!(
            "{key} must be at most {MAX_LABEL_LEN} printable characters"
        )));
    }
    Ok(raw.to_string())
}

fn non_negative(object: &Map<String, Value>, key: &str, max: i64) -> Result<i64, RpcError> {
    let value = opt_i64(object, key, 0)?;
    if value < 0 || value > max {
        return Err(invalid(format!("{key} must be in 0..={max}")));
    }
    Ok(value)
}

fn round_cny(value: f64) -> f64 {
    (value * 1e6).round() / 1e6
}

// ---------------------------------------------------------------------------
// Gateway evidence
// ---------------------------------------------------------------------------

/// What the transport adapter observed on the authenticated channel. This is the
/// only input that can move a node's authoritative state, and the adapter builds
/// it from its own session — never from the peer's message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayEvidence {
    /// Pinned channel identity, e.g. `worker@dg-hk.nvpn#ssh-ed25519:AAAA...`.
    pub identity: String,
    /// Host key fingerprint the connection was accepted against.
    pub fingerprint: String,
    /// Adapter-side session id for this channel instance.
    pub session_id: String,
    /// Monotonic per-identity session generation (1 for the first connection).
    pub generation: i64,
    /// When the adapter observed the channel being alive.
    pub observed_at_ms: i64,
}

impl GatewayEvidence {
    /// Validates and parses the adapter-injected `gatewayEvidence` object.
    pub fn from_value(value: Option<&Value>) -> Result<Self, RpcError> {
        let object = value
            .and_then(Value::as_object)
            .ok_or_else(|| forbidden("gatewayEvidence is required (adapter-injected)"))?;
        let identity = {
            let raw = req_str(object, "identity")?;
            check_identity(raw)?.to_string()
        };
        let fingerprint = bounded_label(object, "fingerprint")?;
        let session_id = bounded_label(object, "sessionId")?;
        if session_id.is_empty() {
            return Err(invalid(
                "gatewayEvidence.sessionId must be a non-empty string",
            ));
        }
        let generation = opt_i64(object, "generation", 0)?;
        if generation < 1 {
            return Err(invalid(
                "gatewayEvidence.generation must be a positive integer",
            ));
        }
        Ok(Self {
            identity,
            fingerprint,
            session_id,
            generation,
            observed_at_ms: opt_i64(object, "observedAtMs", 0)?,
        })
    }

    /// Redacted form for events and dashboards.
    pub fn to_json(&self) -> Value {
        json!({
            "identity": self.identity,
            "generation": self.generation,
            "observedAtMs": self.observed_at_ms,
        })
    }

    /// Wire form, for [`attach_evidence`].
    pub fn to_value(&self) -> Value {
        json!({
            "identity": self.identity,
            "fingerprint": self.fingerprint,
            "sessionId": self.session_id,
            "generation": self.generation,
            "observedAtMs": self.observed_at_ms,
        })
    }
}

fn check_identity(raw: &str) -> Result<&str, RpcError> {
    if raw.is_empty()
        || raw.len() > MAX_LABEL_LEN
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(invalid(
            "gateway identity must be a compact printable token",
        ));
    }
    Ok(raw)
}

/// Copies `params` with the adapter's evidence attached under [`EVIDENCE_KEY`].
/// Anything the peer sent under that key (or any other coordinator-authoritative
/// key) is dropped first, so the injected value is always the trusted one.
pub fn attach_evidence(params: &Value, evidence: &GatewayEvidence) -> Value {
    let mut object = match sanitize_node_params(params).as_object_mut() {
        Some(map) => Value::Object(std::mem::take(map)),
        _ => json!({}),
    };
    let map = object.as_object_mut().expect("object");
    map.insert(EVIDENCE_KEY.to_string(), evidence.to_value());
    object
}

/// Reads the evidence out of params that [`attach_evidence`] produced.
pub fn take_evidence(params: &Value) -> Result<GatewayEvidence, RpcError> {
    GatewayEvidence::from_value(params.as_object().and_then(|m| m.get(EVIDENCE_KEY)))
}

/// Fresh capability for one authenticated channel. Returned by `remote.connect`
/// and pinned by the transport gateway for the rest of that SSH session.
pub fn mint_session_id() -> String {
    format!("s-{}", uuid_v4())
}

/// Turns the transport gateway's injected `nodeId` + `sessionId` into the authority
/// these handlers act on.
///
/// `nodeId` is the forced-command argv value (`remote_transport::gateway` removes
/// anything the peer sent and injects it), and `sessionId` is the capability that
/// Runtime minted for this channel and the gateway pins on every later request.
/// The registry row supplies the identity, generation and fingerprint the rest of
/// this module checks, so a node cannot present itself as anything other than the
/// id its key was forced to.
pub fn channel_evidence(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<GatewayEvidence, RpcError> {
    // Explicit adapter evidence belongs only to coordinator-side node.* calls.
    let object = obj(params)?;
    if object.contains_key(EVIDENCE_KEY) {
        return Err(forbidden(
            "gatewayEvidence is not accepted on a node channel",
        ));
    }
    let node_id = {
        let raw = req_str(object, "nodeId")?;
        check_identity(raw)?.to_string()
    };
    let session_id = {
        let raw = req_str(object, "sessionId")?;
        if raw.len() > MAX_LABEL_LEN || raw.chars().any(char::is_control) {
            return Err(invalid("sessionId is not a valid session capability"));
        }
        raw.to_string()
    };
    let node = tx.node_by_id(&node_id)?.ok_or_else(|| {
        forbidden("node is not registered; remote.connect must precede any other call")
    })?;
    Ok(GatewayEvidence {
        identity: node.identity,
        fingerprint: node.gateway_fingerprint.clone(),
        session_id,
        generation: node.gateway_generation,
        observed_at_ms: now_ms,
    })
}

/// The channel identity for `remote.connect`, before any row exists: the trusted
/// `nodeId` the gateway injected, plus an optional host key fingerprint the
/// adapter may have recorded.
pub fn connect_identity(params: &Value) -> Result<(String, String), RpcError> {
    let object = obj(params)?;
    let node_id = {
        let raw = req_str(object, "nodeId")?;
        check_identity(raw)?.to_string()
    };
    let fingerprint = bounded_label(object, "hostKeyFingerprint")?;
    Ok((node_id, fingerprint))
}

// ---------------------------------------------------------------------------
// Node status (runtime-authoritative)
// ---------------------------------------------------------------------------

/// Authoritative node lifecycle state. Only the adapter, the operator methods and
/// the recovery sweep write these; the node itself never does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeStatus {
    /// Row exists, no live channel observed yet.
    Registered,
    /// Gateway reports a live, authenticated channel.
    Online,
    /// Live, but no new claims; existing leases drain.
    Draining,
    /// Gateway silence past `timeout_ms`: claims blocked, leases released.
    Stale,
    /// Gateway confirmed the channel is down.
    Offline,
    /// Operator suspended the node.
    Suspended,
    /// Revoked; terminal until the identity is re-admitted and re-registers.
    Revoked,
}

impl NodeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            NodeStatus::Registered => "registered",
            NodeStatus::Online => "online",
            NodeStatus::Draining => "draining",
            NodeStatus::Stale => "stale",
            NodeStatus::Offline => "offline",
            NodeStatus::Suspended => "suspended",
            NodeStatus::Revoked => "revoked",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "registered" => NodeStatus::Registered,
            "online" => NodeStatus::Online,
            "draining" => NodeStatus::Draining,
            "stale" => NodeStatus::Stale,
            "offline" => NodeStatus::Offline,
            "suspended" => NodeStatus::Suspended,
            "revoked" => NodeStatus::Revoked,
            _ => return None,
        })
    }

    /// States the gateway adapter is allowed to assert about a channel.
    pub fn gateway_assertable(raw: &str) -> Option<Self> {
        match raw {
            "online" => Some(NodeStatus::Online),
            "draining" => Some(NodeStatus::Draining),
            "offline" => Some(NodeStatus::Offline),
            _ => None,
        }
    }

    /// True when no new claim may be granted in this state.
    pub fn accepts_claims(self) -> bool {
        matches!(self, NodeStatus::Online)
    }
}

// ---------------------------------------------------------------------------
// Method surface
// ---------------------------------------------------------------------------

/// Every mutating remote method (operator, adapter and node-facing).
pub const WRITE_METHODS: &[&str] = &[
    // transport-facing node protocol (see [`NODE_FACING_METHODS`])
    "remote.connect",
    "remote.claim",
    "remote.heartbeat",
    "remote.finish",
    "remote.fail",
    "remote.disconnect",
    // coordinator-side aliases for the same handlers, reachable only over the
    // trusted local IPC / in-process adapter path
    "node.register",
    "node.heartbeat",
    "node.claim",
    "node.renew",
    "node.release",
    // operator / admission control
    "node.admit",
    "node.admissionRevoke",
    "node.report",
    "node.disconnect",
    "node.drain",
    "node.resume",
    "node.suspend",
    "node.revoke",
    "node.unregister",
];

/// The complete node-facing protocol, and it must stay exactly this.
/// `remote_transport::ALLOWED_METHODS` is the SSH forced-command allowlist; these
/// six handlers are what it may forward. `node.*` aliases are *not* node-facing:
/// they exist for the coordinator's own trusted path and would be rejected by
/// [`validate_node_request`].
pub const NODE_FACING_METHODS: &[&str] = &[
    "remote.connect",
    "remote.claim",
    "remote.heartbeat",
    "remote.finish",
    "remote.fail",
    "remote.disconnect",
];

/// Coordinator-side methods that must never be reachable from a node channel.
pub const OPERATOR_METHODS: &[&str] = &[
    "node.admit",
    "node.admissionRevoke",
    "node.report",
    "node.disconnect",
    "node.drain",
    "node.resume",
    "node.suspend",
    "node.revoke",
    "node.unregister",
];

/// Reads: coordinator-side only (they expose the registry, capacity and budget).
pub const READ_METHODS: &[&str] = &[
    "node.list",
    "node.get",
    "node.capacity",
    "node.assignments",
    "node.admissionList",
];

/// Methods a remote node may ask the Runtime to run.
pub fn is_node_facing_method(method: &str) -> bool {
    NODE_FACING_METHODS.contains(&method)
}

pub fn is_read_method(method: &str) -> bool {
    READ_METHODS.contains(&method)
}

pub fn is_write_method(method: &str) -> bool {
    WRITE_METHODS.contains(&method)
}

/// Any method owned by this module (used for Engine routing).
pub fn is_remote_method(method: &str) -> bool {
    is_read_method(method) || is_write_method(method)
}

/// Keys that must never appear in a request that originates from a remote node:
/// coordinator-authoritative fields, or local filesystem / IPC handles.
pub const FORBIDDEN_NODE_KEYS: &[&str] = &[
    EVIDENCE_KEY,
    "nodeId",
    "identity",
    "status",
    "nodeStatus",
    "sessionId",
    "gatewaySessionId",
    "gatewayGeneration",
    "gatewayFingerprint",
    "lastSeenMs",
    "last_seen_ms",
    "reservedCny",
    "spentCny",
    "maxReservedCny",
    "maxLeaseCny",
    "admission",
    "dbPath",
    "db_path",
    "databasePath",
    "sqlitePath",
    "socket",
    "socketPath",
    "endpoint",
    "token",
    "authToken",
    "auth_token",
    "rootPath",
    "projectRoot",
    "homePath",
    "worktreePath",
    "password",
    "secretValue",
    "apikey",
    "apiKey",
];

/// Keys whose string values must not name a local or file-based resource.
pub const PATH_LIKE_KEYS: &[&str] = &[
    "workspace",
    "path",
    "dir",
    "cwd",
    "file",
    "filePath",
    "refUri",
    "uri",
    "url",
];

/// True when a string names something the coordinator would have to open: an
/// absolute path, a traversal, or a `file:`/`sqlite:` style URI.
pub fn looks_like_local_target(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() {
        return false;
    }
    let lower = v.to_ascii_lowercase();
    if lower.starts_with("file:")
        || lower.starts_with("sqlite:")
        || lower.starts_with("sqlcipher:")
        || lower.starts_with("jar:")
        || v.starts_with("\\\\")
    {
        return true;
    }
    if v.starts_with('/') || v.starts_with("./") || v.starts_with("../") || v.starts_with('~') {
        return true;
    }
    let bytes = v.as_bytes();
    if bytes.len() >= 3
        && bytes[1] == b':'
        && bytes[0].is_ascii_alphabetic()
        && matches!(bytes[2], b'\\' | b'/')
    {
        return true;
    }
    v.split(['/', '\\']).any(|segment| segment == "..")
}

fn reject_field(key: &str, value: &Value, depth: usize) -> Result<(), RpcError> {
    if FORBIDDEN_NODE_KEYS.contains(&key) {
        return Err(forbidden(format!(
            "field {key:?} is coordinator-authoritative and may not be sent by a node"
        )));
    }
    if PATH_LIKE_KEYS.contains(&key) {
        if let Some(text) = value.as_str() {
            if looks_like_local_target(text) {
                return Err(forbidden(format!(
                    "field {key:?} must not name a local path or file: URI (remote nodes get no open paths)"
                )));
            }
        }
    }
    match value {
        Value::String(text) => {
            if text.len() > MAX_NODE_STRING_LEN {
                return Err(invalid(format!(
                    "field {key:?} exceeds {MAX_NODE_STRING_LEN} bytes"
                )));
            }
            if text.chars().any(char::is_control) {
                return Err(invalid(format!(
                    "field {key:?} contains control characters"
                )));
            }
        }
        Value::Object(map) => {
            if depth >= MAX_NODE_PARAM_DEPTH {
                return Err(invalid(format!("field {key:?} is nested too deeply")));
            }
            for (child, nested) in map {
                reject_field(child, nested, depth + 1)?;
            }
        }
        Value::Array(items) => {
            if items.len() > 128 {
                return Err(invalid(format!("field {key:?} has too many entries")));
            }
            for item in items {
                reject_field(key, item, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Guards an inbound node-facing request before the adapter injects evidence and
/// forwards it: allowlist check plus the field screen.
pub fn validate_node_request(method: &str, params: &Value) -> Result<(), RpcError> {
    if !is_node_facing_method(method) {
        return Err(forbidden(format!(
            "method {method:?} is not callable by a remote node"
        )));
    }
    let object = obj(params)?;
    for (key, value) in object {
        reject_field(key, value, 0)?;
    }
    Ok(())
}

/// Copies `params` without any field only the coordinator may set. The adapter
/// calls this on the way in, before [`attach_evidence`].
pub fn sanitize_node_params(params: &Value) -> Value {
    fn clean(value: &Value, depth: usize) -> Value {
        match value {
            Value::Object(map) if depth < MAX_NODE_PARAM_DEPTH => {
                let mut out = Map::new();
                for (key, nested) in map {
                    if FORBIDDEN_NODE_KEYS.iter().any(|bad| *bad == key) {
                        continue;
                    }
                    out.insert(key.clone(), clean(nested, depth + 1));
                }
                Value::Object(out)
            }
            Value::Array(items) if depth < MAX_NODE_PARAM_DEPTH => {
                Value::Array(items.iter().map(|item| clean(item, depth + 1)).collect())
            }
            other => other.clone(),
        }
    }
    if params.is_object() {
        clean(params, 0)
    } else {
        Value::Object(Map::new())
    }
}

/// True when the store already carries the Phase 3 schema, so an adapter or the
/// dashboard can degrade gracefully against an older Runtime database.
pub fn has_remote_schema(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='remote_nodes'",
        [],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0)
        > 0
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

const NODE_COLUMNS: &str = "node_id,identity,display_name,status,os,arch,runtime_version,\
     protocol_version,capabilities_json,allowed_dirs_json,allowed_tools_json,sandbox_enforced,\
     max_concurrency,cpu_cores,memory_mb,gpu_count,max_reserved_cny,max_lease_cny,\
     gateway_session_id,gateway_generation,gateway_fingerprint,last_seen_ms,last_node_ping_ms,\
     lease_ttl_ms,timeout_ms";

#[derive(Debug, Clone)]
struct NodeRow {
    node_id: String,
    identity: String,
    display_name: String,
    status: String,
    os: String,
    arch: String,
    runtime_version: String,
    protocol_version: i64,
    capabilities: Vec<String>,
    allowed_dirs: Vec<String>,
    allowed_tools: Vec<String>,
    sandbox_enforced: bool,
    max_concurrency: i64,
    cpu_cores: i64,
    memory_mb: i64,
    gpu_count: i64,
    max_reserved_cny: f64,
    max_lease_cny: f64,
    gateway_session_id: Option<String>,
    gateway_generation: i64,
    gateway_fingerprint: String,
    last_seen_ms: Option<i64>,
    last_node_ping_ms: Option<i64>,
    lease_ttl_ms: i64,
    timeout_ms: i64,
}

fn row_to_node(r: &rusqlite::Row<'_>) -> rusqlite::Result<NodeRow> {
    Ok(NodeRow {
        node_id: r.get(0)?,
        identity: r.get(1)?,
        display_name: r.get(2)?,
        status: r.get(3)?,
        os: r.get(4)?,
        arch: r.get(5)?,
        runtime_version: r.get(6)?,
        protocol_version: r.get(7)?,
        capabilities: parse_list(&r.get::<_, String>(8)?),
        allowed_dirs: parse_list(&r.get::<_, String>(9)?),
        allowed_tools: parse_list(&r.get::<_, String>(10)?),
        sandbox_enforced: r.get::<_, i64>(11)? != 0,
        max_concurrency: r.get(12)?,
        cpu_cores: r.get(13)?,
        memory_mb: r.get(14)?,
        gpu_count: r.get(15)?,
        max_reserved_cny: r.get(16)?,
        max_lease_cny: r.get(17)?,
        gateway_session_id: r.get(18)?,
        gateway_generation: r.get(19)?,
        gateway_fingerprint: r.get(20)?,
        last_seen_ms: r.get(21)?,
        last_node_ping_ms: r.get(22)?,
        lease_ttl_ms: r.get(23)?,
        timeout_ms: r.get(24)?,
    })
}

trait NodeQuery {
    fn node_by_id(&self, node_id: &str) -> Result<Option<NodeRow>, RpcError>;
    fn node_by_identity(&self, identity: &str) -> Result<Option<NodeRow>, RpcError>;
}

impl NodeQuery for Connection {
    fn node_by_id(&self, node_id: &str) -> Result<Option<NodeRow>, RpcError> {
        let sql = format!("SELECT {NODE_COLUMNS} FROM remote_nodes WHERE node_id=?1");
        let mut stmt = self.prepare(&sql).map_err(internal)?;
        stmt.query_row(params![node_id], row_to_node)
            .optional()
            .map_err(internal)
    }

    fn node_by_identity(&self, identity: &str) -> Result<Option<NodeRow>, RpcError> {
        let sql = format!("SELECT {NODE_COLUMNS} FROM remote_nodes WHERE identity=?1");
        let mut stmt = self.prepare(&sql).map_err(internal)?;
        stmt.query_row(params![identity], row_to_node)
            .optional()
            .map_err(internal)
    }
}

impl NodeQuery for Transaction<'_> {
    fn node_by_id(&self, node_id: &str) -> Result<Option<NodeRow>, RpcError> {
        let conn: &Connection = self;
        conn.node_by_id(node_id)
    }

    fn node_by_identity(&self, identity: &str) -> Result<Option<NodeRow>, RpcError> {
        let conn: &Connection = self;
        conn.node_by_identity(identity)
    }
}

impl NodeRow {
    fn status(&self) -> NodeStatus {
        NodeStatus::parse(&self.status).unwrap_or(NodeStatus::Registered)
    }

    /// Milliseconds since the gateway last observed this channel (None: never).
    fn silence_ms(&self, now_ms: i64) -> Option<i64> {
        self.last_seen_ms
            .map(|seen| now_ms.saturating_sub(seen).max(0))
    }
}

#[derive(Debug, Clone)]
struct AdmissionRow {
    identity: String,
    capabilities: Vec<String>,
    allowed_dirs: Vec<String>,
    allowed_tools: Vec<String>,
    max_concurrency: i64,
    cpu_cores: i64,
    memory_mb: i64,
    gpu_count: i64,
    max_reserved_cny: f64,
    max_lease_cny: f64,
    require_confined: bool,
    revoked_at_ms: Option<i64>,
}

impl AdmissionRow {
    fn load(conn: &Connection, identity: &str) -> Result<Option<Self>, RpcError> {
        conn.query_row(
            "SELECT identity,capabilities_json,allowed_dirs_json,allowed_tools_json,\
             max_concurrency,cpu_cores,memory_mb,gpu_count,max_reserved_cny,max_lease_cny,\
             require_confined,revoked_at_ms FROM remote_node_admissions WHERE identity=?1",
            params![identity],
            |r| {
                Ok(AdmissionRow {
                    identity: r.get(0)?,
                    capabilities: parse_list(&r.get::<_, String>(1)?),
                    allowed_dirs: parse_list(&r.get::<_, String>(2)?),
                    allowed_tools: parse_list(&r.get::<_, String>(3)?),
                    max_concurrency: r.get(4)?,
                    cpu_cores: r.get(5)?,
                    memory_mb: r.get(6)?,
                    gpu_count: r.get(7)?,
                    max_reserved_cny: r.get(8)?,
                    max_lease_cny: r.get(9)?,
                    require_confined: r.get::<_, i64>(10)? != 0,
                    revoked_at_ms: r.get(11)?,
                })
            },
        )
        .optional()
        .map_err(internal)
    }

    fn active(&self) -> bool {
        self.revoked_at_ms.is_none()
    }
}

/// Held capacity and budget on one node, always computed from `state='held'`
/// rows so there is no denormalized counter that can drift.
#[derive(Debug, Clone, Copy, Default)]
pub struct NodeUsage {
    pub claims: i64,
    pub cpu: i64,
    pub memory_mb: i64,
    pub gpu: i64,
    pub reserved_cny: f64,
}

/// Spend attributed to the members bound to a node (`resource_usage` is the
/// single actual-charge ledger; this is its per-node projection).
pub fn node_spent_cny(conn: &Connection, node_id: &str) -> Result<f64, RpcError> {
    conn.query_row(
        "SELECT COALESCE(SUM(r.amount),0.0) FROM resource_usage r \
         JOIN swarm_members m ON m.id=r.member_id \
         WHERE m.node_id=?1 AND upper(r.unit)='CNY'",
        params![node_id],
        |r| r.get::<_, f64>(0),
    )
    .map_err(internal)
}

fn held_usage(conn: &Connection, node_id: &str) -> Result<NodeUsage, RpcError> {
    let usage = conn
        .query_row(
            "SELECT COUNT(*),COALESCE(SUM(cpu),0),COALESCE(SUM(memory_mb),0),\
             COALESCE(SUM(gpu),0),COALESCE(SUM(amount_cny),0.0) \
             FROM remote_reservations WHERE node_id=?1 AND state='held'",
            params![node_id],
            |r| {
                Ok(NodeUsage {
                    claims: r.get(0)?,
                    cpu: r.get(1)?,
                    memory_mb: r.get(2)?,
                    gpu: r.get(3)?,
                    reserved_cny: r.get(4)?,
                })
            },
        )
        .unwrap_or_default();
    Ok(usage)
}

fn node_ids_for_identity(conn: &Connection, identity: &str) -> Vec<String> {
    let Ok(mut stmt) =
        conn.prepare("SELECT node_id FROM remote_nodes WHERE identity=?1 ORDER BY node_id")
    else {
        return Vec::new();
    };
    let rows = match stmt.query_map(params![identity], |r| r.get::<_, String>(0)) {
        Ok(rows) => rows,
        Err(_) => return Vec::new(),
    };
    rows.filter_map(Result::ok).collect()
}

// ---------------------------------------------------------------------------
// Grant matching (the same rules the local scheduler applies; parity is tested)
// ---------------------------------------------------------------------------

/// Directory grant match, identical to `collab`'s rule: exact, sub-directory or
/// the `*` wildcard.
fn dir_allowed(allowed: &[String], required: &str) -> bool {
    allowed.iter().any(|entry| {
        let entry = entry.trim_end_matches('/');
        entry == "*"
            || entry == required
            || (!entry.is_empty() && required.starts_with(&format!("{entry}/")))
    })
}

fn cap_granted(granted: &[String], required: &str) -> bool {
    granted.iter().any(|c| c == required || c == "*")
}

fn tool_granted(granted: &[String], required: &str) -> bool {
    granted.iter().any(|t| t == required || t == "*")
}

fn missing_caps(granted: &[String], required: &[String]) -> Vec<String> {
    required
        .iter()
        .filter(|needed| !cap_granted(granted, needed))
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Admission (operator-only)
// ---------------------------------------------------------------------------

/// Operator allowlists a gateway identity for remote work and sets its ceilings.
pub fn admit_node(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let identity = {
        let raw = req_str(object, "identity")?;
        check_identity(raw)?.to_string()
    };
    let display_name = bounded_label(object, "displayName")?;
    let capabilities = string_list(object, "capabilities")?;
    let allowed_dirs = string_list(object, "allowedDirs")?;
    let allowed_tools = string_list(object, "allowedTools")?;
    let max_concurrency = non_negative(object, "maxConcurrency", MAX_NODE_CONCURRENCY)?;
    let cpu_cores = non_negative(object, "cpuCores", 4_096)?;
    let memory_mb = non_negative(object, "memoryMb", 4_194_304)?;
    let gpu_count = non_negative(object, "gpuCount", 64)?;
    let max_reserved_cny = opt_f64(object, "maxReservedCny", 0.0)?;
    let max_lease_cny = opt_f64(object, "maxLeaseCny", 0.0)?;
    if max_lease_cny > max_reserved_cny {
        return Err(invalid(
            "maxLeaseCny must not exceed maxReservedCny (the per-node budget cap)",
        ));
    }
    let require_confined = opt_bool(object, "requireConfined", true)?;
    let added_by = {
        let raw = bounded_label(object, "addedBy")?;
        if raw.is_empty() {
            "user".to_string()
        } else {
            raw
        }
    };

    let existing = AdmissionRow::load(tx, &identity)?;
    if existing.is_some() {
        tx.execute(
            "UPDATE remote_node_admissions SET display_name=?1,capabilities_json=?2,\
             allowed_dirs_json=?3,allowed_tools_json=?4,max_concurrency=?5,cpu_cores=?6,\
             memory_mb=?7,gpu_count=?8,max_reserved_cny=?9,max_lease_cny=?10,require_confined=?11,\
             revoked_at_ms=NULL WHERE identity=?12",
            params![
                display_name,
                json_array(&capabilities),
                json_array(&allowed_dirs),
                json_array(&allowed_tools),
                max_concurrency,
                cpu_cores,
                memory_mb,
                gpu_count,
                max_reserved_cny,
                max_lease_cny,
                require_confined as i64,
                identity
            ],
        )
        .map_err(tx_err)?;
    } else {
        tx.execute(
            "INSERT INTO remote_node_admissions(identity,display_name,capabilities_json,\
             allowed_dirs_json,allowed_tools_json,max_concurrency,cpu_cores,memory_mb,gpu_count,\
             max_reserved_cny,max_lease_cny,require_confined,added_by,created_at_ms,revoked_at_ms) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,NULL)",
            params![
                identity,
                display_name,
                json_array(&capabilities),
                json_array(&allowed_dirs),
                json_array(&allowed_tools),
                max_concurrency,
                cpu_cores,
                memory_mb,
                gpu_count,
                max_reserved_cny,
                max_lease_cny,
                require_confined as i64,
                added_by,
                now_ms
            ],
        )
        .map_err(tx_err)?;
    }

    let mut events = vec![NewEvent::new(
        "node.admitted",
        json!({
            "nodeIdentity": identity,
            "capabilities": capabilities,
            "maxConcurrency": max_concurrency,
            "cpuCores": cpu_cores,
            "memoryMb": memory_mb,
            "gpuCount": gpu_count,
            "maxReservedCny": max_reserved_cny,
            "maxLeaseCny": max_lease_cny,
            "requireConfined": require_confined,
            "addedBy": added_by,
            "replaced": existing.is_some(),
        }),
    )];
    // Re-admission may have tightened the ceilings: re-clamp what is registered
    // so a node can never keep working under a grant that no longer exists.
    let bound = node_ids_for_identity(tx, &identity);
    for node_id in &bound {
        clamp_node_to_admission(tx, node_id, now_ms, &mut events)?;
    }
    Ok((
        json!({
            "identity": identity,
            "maxConcurrency": max_concurrency,
            "maxReservedCny": max_reserved_cny,
            "maxLeaseCny": max_lease_cny,
            "boundNodes": bound.len(),
        }),
        events,
    ))
}

/// Operator revokes an identity: its nodes stop accepting claims and release what
/// they hold. Rows stay for audit.
pub fn revoke_admission(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let identity = {
        let raw = req_str(object, "identity")?;
        check_identity(raw)?.to_string()
    };
    let reason = {
        let raw = bounded_label(object, "reason")?;
        if raw.is_empty() {
            "admission_revoked".to_string()
        } else {
            raw
        }
    };
    let updated = tx
        .execute(
            "UPDATE remote_node_admissions SET revoked_at_ms=?1 WHERE identity=?2 \
             AND revoked_at_ms IS NULL",
            params![now_ms, identity],
        )
        .map_err(tx_err)?;
    let mut events = Vec::new();
    let nodes = node_ids_for_identity(tx, &identity);
    for node_id in &nodes {
        release_node_leases(tx, node_id, "admission_revoked", false, now_ms, &mut events)?;
        set_node_status(
            tx,
            node_id,
            NodeStatus::Suspended,
            "operator",
            &reason,
            now_ms,
            &mut events,
        )?;
    }
    Ok((
        json!({ "identity": identity, "revoked": updated > 0, "nodes": nodes }),
        events,
    ))
}

/// Re-clamps a registered node to its current admission ceiling.
fn clamp_node_to_admission(
    tx: &Transaction<'_>,
    node_id: &str,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<bool, RpcError> {
    let Some(node) = tx.node_by_id(node_id)? else {
        return Ok(false);
    };
    let Some(admission) = AdmissionRow::load(tx, &node.identity)? else {
        return Ok(false);
    };
    let caps = intersect_ceiling(&admission.capabilities, &node.capabilities);
    let dirs = intersect_ceiling(&admission.allowed_dirs, &node.allowed_dirs);
    let tools = intersect_ceiling(&admission.allowed_tools, &node.allowed_tools);
    let max_concurrency = node.max_concurrency.min(admission.max_concurrency);
    let cpu_cores = node.cpu_cores.min(admission.cpu_cores);
    let memory_mb = node.memory_mb.min(admission.memory_mb);
    let gpu_count = node.gpu_count.min(admission.gpu_count);
    let max_reserved_cny = node.max_reserved_cny.min(admission.max_reserved_cny);
    let max_lease_cny = node.max_lease_cny.min(admission.max_lease_cny);
    let changed = caps != node.capabilities
        || dirs != node.allowed_dirs
        || tools != node.allowed_tools
        || max_concurrency != node.max_concurrency
        || cpu_cores != node.cpu_cores
        || memory_mb != node.memory_mb
        || gpu_count != node.gpu_count
        || (max_reserved_cny - node.max_reserved_cny).abs() > 1e-9
        || (max_lease_cny - node.max_lease_cny).abs() > 1e-9;
    if changed {
        tx.execute(
            "UPDATE remote_nodes SET capabilities_json=?1,allowed_dirs_json=?2,\
             allowed_tools_json=?3,max_concurrency=?4,cpu_cores=?5,memory_mb=?6,gpu_count=?7,\
             max_reserved_cny=?8,max_lease_cny=?9,updated_at_ms=?10 WHERE node_id=?11",
            params![
                json_array(&caps),
                json_array(&dirs),
                json_array(&tools),
                max_concurrency,
                cpu_cores,
                memory_mb,
                gpu_count,
                max_reserved_cny,
                max_lease_cny,
                now_ms,
                node_id
            ],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "node.clamped",
            json!({
                "nodeId": node_id,
                "capabilities": caps,
                "maxConcurrency": max_concurrency,
                "cpuCores": cpu_cores,
                "memoryMb": memory_mb,
                "gpuCount": gpu_count,
                "maxReservedCny": max_reserved_cny,
                "maxLeaseCny": max_lease_cny,
                "reason": "admission_ceiling",
            }),
        ));
    }
    Ok(changed)
}

/// Keeps what the ceiling permits. A `*` ceiling permits everything declared.
fn intersect_ceiling(ceiling: &[String], declared: &[String]) -> Vec<String> {
    if ceiling.iter().any(|c| c == "*") {
        return declared.to_vec();
    }
    declared
        .iter()
        .filter(|value| value.as_str() != "*" && ceiling.iter().any(|c| c == *value))
        .cloned()
        .collect()
}

/// Declared entries the ceiling does not cover.
fn within_ceiling(ceiling: &[String], declared: &[String]) -> Vec<String> {
    if ceiling.iter().any(|c| c == "*") {
        return Vec::new();
    }
    declared
        .iter()
        .filter(|value| value.as_str() == "*" || !ceiling.iter().any(|c| c == *value))
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Registration (adapter-driven: the node declares, the gateway decides)
// ---------------------------------------------------------------------------

/// Registers, or re-registers, a node against a gateway-verified identity.
///
/// `params` is the peer's self-description; it is only ever accepted as a subset
/// of the admission ceiling. Identity, session and status come from `evidence`,
/// which the adapter owns.
pub fn register_node(
    tx: &Transaction<'_>,
    evidence: &GatewayEvidence,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let admission = AdmissionRow::load(tx, &evidence.identity)?.ok_or_else(|| {
        forbidden(format!(
            "gateway identity {:?} is not admitted; nothing can register against it",
            evidence.identity
        ))
    })?;
    if !admission.active() {
        return Err(forbidden("gateway identity was revoked by an operator"));
    }
    if let Some(requested) = opt_str(object, "nodeId") {
        // The node id is the admitted channel identity; a channel may not
        // register itself as some other node's id.
        if requested != evidence.identity {
            return Err(forbidden(
                "nodeId must equal the gateway identity the channel was forced to",
            ));
        }
    }

    let display_name = bounded_label(object, "displayName")?;
    let declared_caps = string_list(object, "capabilities")?;
    let declared_dirs = if object.contains_key("allowedDirs") {
        string_list(object, "allowedDirs")?
    } else {
        admission.allowed_dirs.clone()
    };
    let declared_tools = if object.contains_key("allowedTools") {
        string_list(object, "allowedTools")?
    } else {
        admission.allowed_tools.clone()
    };
    let over_caps = within_ceiling(&admission.capabilities, &declared_caps);
    let over_dirs = within_ceiling(&admission.allowed_dirs, &declared_dirs);
    let over_tools = within_ceiling(&admission.allowed_tools, &declared_tools);
    if !over_caps.is_empty() || !over_dirs.is_empty() || !over_tools.is_empty() {
        return Err(RpcError::with_details(
            ErrorCode::Forbidden,
            "registration declares grants outside the admission allowlist",
            json!({
                "capabilities": over_caps,
                "dirs": over_dirs,
                "tools": over_tools,
                "policy": "the operator's admission is the ceiling; a node cannot widen itself",
            }),
        ));
    }
    let os = bounded_label(object, "os")?;
    let arch = bounded_label(object, "arch")?;
    let runtime_version = bounded_label(object, "runtimeVersion")?;
    let protocol_version = non_negative(object, "protocolVersion", 1)?;
    if protocol_version != 1 {
        return Err(invalid(
            "protocolVersion must equal the supported version 1",
        ));
    }
    let sandbox_enforced = opt_bool(object, "sandboxEnforced", false)?;
    if admission.require_confined && !sandbox_enforced {
        return Err(forbidden(
            "this admission requires an OS-enforced sandbox on the node (requireConfined)",
        ));
    }

    // Clamp, never widen.
    let capabilities = intersect_ceiling(&admission.capabilities, &declared_caps);
    let allowed_dirs = intersect_ceiling(&admission.allowed_dirs, &declared_dirs);
    let allowed_tools = intersect_ceiling(&admission.allowed_tools, &declared_tools);
    let max_concurrency = opt_i64(object, "maxConcurrency", 1)?
        .clamp(0, admission.max_concurrency.min(MAX_NODE_CONCURRENCY));
    let cpu_cores =
        opt_i64(object, "cpuCores", admission.cpu_cores)?.clamp(0, admission.cpu_cores.max(0));
    let memory_mb = opt_i64(object, "memoryMb", 0)?.clamp(0, admission.memory_mb.max(0));
    let gpu_count = opt_i64(object, "gpuCount", 0)?.clamp(0, admission.gpu_count.max(0));
    let max_reserved_cny = opt_f64(object, "maxReservedCny", admission.max_reserved_cny)?
        .min(admission.max_reserved_cny);
    let max_lease_cny =
        opt_f64(object, "maxLeaseCny", admission.max_lease_cny)?.min(admission.max_lease_cny);
    let lease_ttl_ms = opt_i64(object, "leaseTtlMs", DEFAULT_NODE_LEASE_TTL_MS)?;
    if !(1..=MAX_NODE_LEASE_TTL_MS).contains(&lease_ttl_ms) {
        return Err(invalid("leaseTtlMs must be between 1 and 3600000"));
    }
    let timeout_ms = opt_i64(object, "timeoutMs", DEFAULT_NODE_TIMEOUT_MS)?;
    if !(1..=MAX_NODE_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(invalid("timeoutMs must be between 1 and 86400000"));
    }

    let mut events = Vec::new();
    let existing = tx.node_by_identity(&evidence.identity)?;
    let (node_id, reconnected) = match existing {
        Some(node)
            if matches!(
                node.status(),
                NodeStatus::Suspended | NodeStatus::Draining | NodeStatus::Revoked
            ) =>
        {
            return Err(conflict(
                "operator must resume or re-admit the node before reconnect",
            ));
        }
        Some(node) => {
            if evidence.generation < node.gateway_generation {
                return Err(conflict(format!(
                    "stale gateway session (generation {} < {})",
                    evidence.generation, node.gateway_generation
                )));
            }
            let session_changed = node
                .gateway_session_id
                .as_deref()
                .map(|current| current != evidence.session_id)
                .unwrap_or(true);
            if (evidence.generation > node.gateway_generation || session_changed)
                && node.status != NodeStatus::Offline.as_str()
            {
                // A new channel instance proves the previous one is gone, which
                // is the gateway's confirmation that its worker processes
                // stopped. Fence their writes before accepting new work.
                release_node_leases(
                    tx,
                    &node.node_id,
                    "gateway_reconnect",
                    true,
                    now_ms,
                    &mut events,
                )?;
            }
            tx.execute(
                "UPDATE remote_nodes SET display_name=?1,status='online',os=?2,arch=?3,\
                 runtime_version=?4,protocol_version=?5,capabilities_json=?6,allowed_dirs_json=?7,\
                 allowed_tools_json=?8,sandbox_enforced=?9,max_concurrency=?10,cpu_cores=?11,\
                 memory_mb=?12,gpu_count=?13,max_reserved_cny=?14,max_lease_cny=?15,\
                 gateway_session_id=?16,gateway_generation=?17,gateway_fingerprint=?18,\
                 last_seen_ms=?19,status_reason='registered',status_changed_at_ms=?19,\
                 updated_at_ms=?19 WHERE node_id=?20",
                params![
                    display_name,
                    os,
                    arch,
                    runtime_version,
                    protocol_version,
                    json_array(&capabilities),
                    json_array(&allowed_dirs),
                    json_array(&allowed_tools),
                    sandbox_enforced as i64,
                    max_concurrency,
                    cpu_cores,
                    memory_mb,
                    gpu_count,
                    max_reserved_cny,
                    max_lease_cny,
                    evidence.session_id,
                    evidence.generation,
                    evidence.fingerprint,
                    now_ms,
                    node.node_id
                ],
            )
            .map_err(tx_err)?;
            (node.node_id, true)
        }
        None => {
            // The node id *is* the admitted channel identity: the transport's
            // forced-command argv is what names a node, so there is no second
            // identifier for a peer to guess or collide with.
            let node_id = evidence.identity.clone();
            tx.execute(
                "INSERT INTO remote_nodes(node_id,identity,display_name,status,os,arch,runtime_version,\
                 protocol_version,capabilities_json,allowed_dirs_json,allowed_tools_json,sandbox_enforced,\
                 max_concurrency,cpu_cores,memory_mb,gpu_count,max_reserved_cny,max_lease_cny,\
                 gateway_session_id,gateway_generation,gateway_fingerprint,last_seen_ms,last_node_ping_ms,\
                 lease_ttl_ms,timeout_ms,status_reason,status_changed_at_ms,registered_at_ms,\
                 registered_by,updated_at_ms) \
                 VALUES(?1,?2,?3,'online',?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,\
                 ?18,?19,?20,?21,NULL,?22,?23,'registered',?21,?21,'gateway',?21)",
                params![
                    node_id,
                    evidence.identity,
                    display_name,
                    os,
                    arch,
                    runtime_version,
                    protocol_version,
                    json_array(&capabilities),
                    json_array(&allowed_dirs),
                    json_array(&allowed_tools),
                    sandbox_enforced as i64,
                    max_concurrency,
                    cpu_cores,
                    memory_mb,
                    gpu_count,
                    max_reserved_cny,
                    max_lease_cny,
                    evidence.session_id,
                    evidence.generation,
                    evidence.fingerprint,
                    now_ms,
                    lease_ttl_ms,
                    timeout_ms
                ],
            )
            .map_err(tx_err)?;
            (node_id, false)
        }
    };

    events.push(NewEvent::new(
        if reconnected {
            "node.reconnected"
        } else {
            "node.registered"
        },
        json!({
            "nodeId": node_id,
            "nodeIdentity": evidence.identity,
            "generation": evidence.generation,
            "capabilities": capabilities,
            "maxConcurrency": max_concurrency,
            "cpuCores": cpu_cores,
            "memoryMb": memory_mb,
            "gpuCount": gpu_count,
            "sandboxEnforced": sandbox_enforced,
            "maxReservedCny": max_reserved_cny,
            "maxLeaseCny": max_lease_cny,
            "leaseTtlMs": lease_ttl_ms,
            "timeoutMs": timeout_ms,
            "status": NodeStatus::Online.as_str(),
            "authority": "gateway",
        }),
    ));
    Ok((
        json!({
            "nodeId": node_id,
            "status": NodeStatus::Online.as_str(),
            "generation": evidence.generation,
            "sessionId": evidence.session_id,
            "reconnected": reconnected,
            "effective": {
                "capabilities": capabilities,
                "allowedDirs": allowed_dirs,
                "allowedTools": allowed_tools,
                "maxConcurrency": max_concurrency,
                "cpuCores": cpu_cores,
                "memoryMb": memory_mb,
                "gpuCount": gpu_count,
                "maxReservedCny": max_reserved_cny,
                "maxLeaseCny": max_lease_cny,
                "leaseTtlMs": lease_ttl_ms,
                "timeoutMs": timeout_ms,
            },
        }),
        events,
    ))
}

fn set_node_status(
    tx: &Transaction<'_>,
    node_id: &str,
    status: NodeStatus,
    authority: &str,
    reason: &str,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<bool, RpcError> {
    let Some(node) = tx.node_by_id(node_id)? else {
        return Ok(false);
    };
    if node.status == status.as_str() {
        return Ok(false);
    }
    tx.execute(
        "UPDATE remote_nodes SET status=?1,status_reason=?2,status_changed_at_ms=?3,\
         updated_at_ms=?3 WHERE node_id=?4",
        params![status.as_str(), reason, now_ms, node_id],
    )
    .map_err(tx_err)?;
    events.push(NewEvent::new(
        "node.status_changed",
        json!({
            "nodeId": node_id,
            "from": node.status,
            "to": status.as_str(),
            "reason": reason,
            "authority": authority,
            "atMs": now_ms,
        }),
    ));
    Ok(true)
}

/// Applies the adapter's authoritative observation of a channel. `state` is
/// restricted to what a gateway can actually see (`online`/`draining`/`offline`).
pub fn report_gateway(
    tx: &Transaction<'_>,
    evidence: &GatewayEvidence,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let node_id = req_str(object, "nodeId")?;
    let raw_state = req_str(object, "state")?;
    let Some(asserted) = NodeStatus::gateway_assertable(raw_state) else {
        return Err(invalid(format!(
            "a gateway report may only assert online|draining|offline; {raw_state:?} is coordinator-only"
        )));
    };
    let node = tx
        .node_by_id(node_id)?
        .ok_or_else(|| not_found("node not found"))?;
    if node.identity != evidence.identity {
        return Err(forbidden(
            "gateway identity does not match this node's binding",
        ));
    }
    if evidence.generation < node.gateway_generation {
        return Err(conflict(format!(
            "stale gateway session (generation {} < {})",
            evidence.generation, node.gateway_generation
        )));
    }
    let reason = bounded_label(object, "reason")?;
    let mut events = Vec::new();
    let mut released = 0usize;
    match asserted {
        NodeStatus::Offline => {
            let session_closed = opt_bool(object, "sessionClosed", true)?;
            released = release_node_leases(
                tx,
                node_id,
                "gateway_offline",
                session_closed,
                now_ms,
                &mut events,
            )?;
            set_node_status(
                tx,
                node_id,
                NodeStatus::Offline,
                "gateway",
                &reason,
                now_ms,
                &mut events,
            )?;
            if session_closed {
                tx.execute(
                    "UPDATE remote_nodes SET last_seen_ms=NULL,gateway_session_id=NULL,\
                     updated_at_ms=?1 WHERE node_id=?2",
                    params![now_ms, node_id],
                )
                .map_err(tx_err)?;
            }
        }
        NodeStatus::Draining => {
            tx.execute(
                "UPDATE remote_nodes SET status='draining',gateway_session_id=?1,\
                 gateway_generation=?2,gateway_fingerprint=?3,last_seen_ms=?4,status_reason=?5,\
                 status_changed_at_ms=?4,updated_at_ms=?4 WHERE node_id=?6",
                params![
                    evidence.session_id,
                    evidence.generation,
                    evidence.fingerprint,
                    now_ms,
                    reason,
                    node_id
                ],
            )
            .map_err(tx_err)?;
            events.push(NewEvent::new(
                "node.status_changed",
                json!({
                    "nodeId": node_id,
                    "from": node.status,
                    "to": NodeStatus::Draining.as_str(),
                    "reason": reason,
                    "authority": "gateway",
                    "atMs": now_ms,
                }),
            ));
        }
        NodeStatus::Online => {
            if evidence.generation > node.gateway_generation
                || node.gateway_session_id.as_deref() != Some(evidence.session_id.as_str())
            {
                released = release_node_leases(
                    tx,
                    node_id,
                    "gateway_reconnect",
                    true,
                    now_ms,
                    &mut events,
                )?;
            }
            tx.execute(
                "UPDATE remote_nodes SET status='online',gateway_session_id=?1,\
                 gateway_generation=?2,gateway_fingerprint=?3,last_seen_ms=?4,status_reason=?5,\
                 status_changed_at_ms=?4,updated_at_ms=?4 WHERE node_id=?6",
                params![
                    evidence.session_id,
                    evidence.generation,
                    evidence.fingerprint,
                    now_ms,
                    reason,
                    node_id
                ],
            )
            .map_err(tx_err)?;
            if node.status != NodeStatus::Online.as_str() {
                events.push(NewEvent::new(
                    "node.status_changed",
                    json!({
                        "nodeId": node_id,
                        "from": node.status,
                        "to": NodeStatus::Online.as_str(),
                        "reason": reason,
                        "authority": "gateway",
                        "atMs": now_ms,
                    }),
                ));
            }
        }
        _ => return Err(invalid("unreachable gateway state")),
    }
    Ok((
        json!({
            "nodeId": node_id,
            "status": asserted.as_str(),
            "authority": "gateway",
            "releasedLeases": released,
        }),
        events,
    ))
}

/// Gateway-reported session teardown: releases everything the node held and, when
/// the adapter confirms the channel (and therefore its forced-command process
/// tree) closed, ends the stale writer registrations so the coordinator can
/// re-dispatch.
pub fn disconnect_node(
    tx: &Transaction<'_>,
    evidence: Option<&GatewayEvidence>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let node_id = req_str(object, "nodeId")?;
    let node = tx
        .node_by_id(node_id)?
        .ok_or_else(|| not_found("node not found"))?;
    if let Some(evidence) = evidence {
        if node.identity != evidence.identity {
            return Err(forbidden(
                "gateway identity does not match this node's binding",
            ));
        }
        if evidence.generation != node.gateway_generation
            || !node
                .gateway_session_id
                .as_deref()
                .is_some_and(|sid| constant_time_eq(sid, &evidence.session_id))
        {
            return Err(conflict("stale gateway session for a disconnect report"));
        }
    }
    let reason = {
        let raw = bounded_label(object, "reason")?;
        if raw.is_empty() {
            "gateway_session_closed".to_string()
        } else {
            raw
        }
    };
    let session_closed = opt_bool(object, "sessionClosed", evidence.is_some())?;
    let mut events = Vec::new();
    let released = release_node_leases(tx, node_id, &reason, session_closed, now_ms, &mut events)?;
    set_node_status(
        tx,
        node_id,
        NodeStatus::Offline,
        "gateway",
        &reason,
        now_ms,
        &mut events,
    )?;
    if session_closed {
        tx.execute(
            "UPDATE remote_nodes SET last_seen_ms=NULL,gateway_session_id=NULL,updated_at_ms=?1 \
             WHERE node_id=?2",
            params![now_ms, node_id],
        )
        .map_err(tx_err)?;
    }
    Ok((
        json!({
            "nodeId": node_id,
            "status": NodeStatus::Offline.as_str(),
            "releasedLeases": released,
            "sessionClosed": session_closed,
            "reason": reason,
        }),
        events,
    ))
}

// ---------------------------------------------------------------------------
// Transport protocol (the six node-facing methods)
// ---------------------------------------------------------------------------

/// `remote.connect`: the first call on a channel.
///
/// The identity is the `nodeId` the gateway injected from its forced-command argv
/// (design: `docs/swarm-remote-transport.md`), and it must have been admitted by an
/// operator beforehand. A fresh random session capability is minted here and
/// rotated on every connect, which is what fences a previous session's workers:
/// their capability stops matching the row the moment the channel reconnects.
pub fn connect_node(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let (node_id, fingerprint) = connect_identity(params)?;
    let generation = tx
        .node_by_id(&node_id)?
        .map(|node| node.gateway_generation)
        .unwrap_or(0)
        + 1;
    let evidence = GatewayEvidence {
        identity: node_id,
        fingerprint,
        session_id: mint_session_id(),
        generation,
        observed_at_ms: now_ms,
    };
    let (mut value, events) = register_node(tx, &evidence, params, now_ms)?;
    if let Some(map) = value.as_object_mut() {
        map.insert("sessionId".to_string(), json!(evidence.session_id));
        map.insert("generation".to_string(), json!(evidence.generation));
        map.insert("serverTimeMs".to_string(), json!(now_ms));
        map.insert("authority".to_string(), json!("runtime"));
    }
    Ok((value, events))
}

/// `remote.finish`: the worker says the task is done, with the evidence the
/// completion gate needs. Delegates to the normal `collab` protocol so a remote
/// result passes exactly the same quality gate as a local one, then frees the
/// node's reservation.
pub fn finish_claim(
    tx: &Transaction<'_>,
    root: &crate::paths::SwarmRoot,
    policy: &crate::config::RiskPolicy,
    evidence: &GatewayEvidence,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let mut events = Vec::new();
    let node = authorize_node(tx, evidence, params, now_ms, false, &mut events)?;
    let object = obj(params)?;
    let lease_id = req_str(object, "leaseId")?;
    let token = opt_i64(object, "fencingToken", -1)?;
    let lease = validate_node_lease(tx, &node, lease_id, token, now_ms)?;
    // A remote worker supplies content, never an authority-bearing reference.
    if ["deliverable", "digest", "refUri", "evidence"]
        .iter()
        .any(|key| object.contains_key(*key))
    {
        return Err(invalid(
            "remote.finish accepts reportText, not deliverable metadata",
        ));
    }
    let add = json!({
        "taskId": lease.task_id, "leaseId": lease_id, "fencingToken": token,
        "kind": "report", "reportText": params["reportText"],
        "summary": "Remote worker report",
        "evidence": {"nodeId": node.node_id, "generation": node.gateway_generation,
                     "report": {"source": "remote"}},
    });
    let (published, mut appended) =
        crate::reports::write(tx, root, "deliverable.add", &add, now_ms, policy)?;
    let deliverable_id = &published["deliverableId"];
    events.append(&mut appended);
    // The worker finished, so its writer registration is closed by this call; the
    // lease ends inside `task.complete`.
    force_end_writers_for_lease(tx, lease_id, "node_finished", now_ms, &mut events)?;
    let complete = json!({ "leaseId": lease_id, "fencingToken": token });
    let (mut value, mut appended) =
        crate::reports::write(tx, root, "task.complete", &complete, now_ms, policy)?;
    value["digest"] = published["digest"].clone();
    events.append(&mut appended);
    release_reservation(tx, lease_id, "finished", now_ms, &mut events)?;
    if let Some(map) = value.as_object_mut() {
        map.insert("nodeId".to_string(), json!(node.node_id));
        map.insert("leaseId".to_string(), json!(lease_id));
        map.insert("deliverableId".to_string(), json!(deliverable_id));
        map.insert("remote".to_string(), json!(true));
    }
    Ok((value, events))
}

/// `remote.fail`: the worker cannot complete this attempt. Delegates to the normal
/// `task.fail` protocol (attempt accounting, rework or paused, coordinator
/// re-dispatch) and frees the reservation.
pub fn fail_claim(
    tx: &Transaction<'_>,
    root: &crate::paths::SwarmRoot,
    policy: &crate::config::RiskPolicy,
    evidence: &GatewayEvidence,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let mut events = Vec::new();
    let node = authorize_node(tx, evidence, params, now_ms, false, &mut events)?;
    let object = obj(params)?;
    let lease_id = req_str(object, "leaseId")?;
    let token = opt_i64(object, "fencingToken", -1)?;
    let lease = validate_node_lease(tx, &node, lease_id, token, now_ms)?;
    let reason = {
        let raw = bounded_label(object, "reason")?;
        if raw.is_empty() {
            "remote worker reported failure".to_string()
        } else {
            raw
        }
    };
    force_end_writers_for_lease(tx, lease_id, "node_failed", now_ms, &mut events)?;
    let fail = json!({ "leaseId": lease_id, "fencingToken": token, "reason": reason });
    let (mut value, mut appended) =
        crate::collab::handle(tx, root, "task.fail", &fail, now_ms, policy)?;
    events.append(&mut appended);
    release_reservation(tx, lease_id, "failed", now_ms, &mut events)?;
    if let Some(map) = value.as_object_mut() {
        map.insert("nodeId".to_string(), json!(node.node_id));
        map.insert("leaseId".to_string(), json!(lease_id));
        map.insert("taskId".to_string(), json!(lease.task_id));
        map.insert("remote".to_string(), json!(true));
    }
    Ok((value, events))
}

// ---------------------------------------------------------------------------
// Authorization of a node-initiated call
// ---------------------------------------------------------------------------

/// Validates the calling node against its runtime-authoritative binding, then
/// returns the row. A node may only ever act as the identity the gateway pinned.
fn authorize_node(
    tx: &Transaction<'_>,
    evidence: &GatewayEvidence,
    params: &Value,
    now_ms: i64,
    require_online: bool,
    events: &mut Vec<NewEvent>,
) -> Result<NodeRow, RpcError> {
    let _ = &events;
    let object = obj(params)?;
    let node_id = req_str(object, "nodeId")?;
    let node = tx
        .node_by_id(node_id)?
        .ok_or_else(|| not_found("node not found"))?;
    if node.identity != evidence.identity {
        return Err(forbidden(
            "the authenticated channel does not own this node id",
        ));
    }
    if evidence.generation < node.gateway_generation {
        return Err(conflict(
            "stale gateway session: this channel generation no longer owns the node",
        ));
    }
    let session_matches = node
        .gateway_session_id
        .as_deref()
        .map(|current| constant_time_eq(current, &evidence.session_id))
        .unwrap_or(false);
    if !session_matches {
        // The row's session was rotated (new connect) or cleared (disconnect). The
        // holder of the old capability has no authority, and its processes are the
        // ones the new session displaced.
        return Err(conflict(
            "session capability is not current for this node; the node must connect again",
        ));
    }
    let silence = node
        .silence_ms(now_ms)
        .ok_or_else(|| conflict("node has no live gateway observation; connect again"))?;
    if silence > node.timeout_ms {
        return Err(conflict(format!(
            "node {} was silent for {silence}ms (timeout {}ms); the adapter must re-register it",
            node.node_id, node.timeout_ms
        )));
    }
    if require_online && !node.status().accepts_claims() {
        return Err(conflict(format!(
            "node status '{}' accepts no remote work",
            node.status
        )));
    }
    // A call that arrives on a validated channel *is* a gateway observation: the
    // Runtime's own transport delivered the bytes. This is the only liveness stamp a
    // node-initiated call may leave behind -- never a status, capability or budget.
    tx.execute(
        "UPDATE remote_nodes SET last_seen_ms=?1, updated_at_ms=?1 WHERE node_id=?2",
        params![now_ms, node_id],
    )
    .map_err(tx_err)?;
    let mut refreshed = node;
    refreshed.last_seen_ms = Some(now_ms);
    Ok(refreshed)
}

/// `ssh`-style constant-time string compare for session capabilities.
fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left, right) in a.iter().zip(b.iter()) {
        diff |= left ^ right;
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// Heartbeat
// ---------------------------------------------------------------------------

/// Node-side liveness ping. It moves `last_node_ping_ms` only: status and
/// `last_seen_ms` belong to the gateway (design 036: a heartbeat proves liveness,
/// never progress or authority). The response is where the Runtime fences a worker
/// whose lease is gone and tells it what to do next.
pub fn heartbeat_node(
    tx: &Transaction<'_>,
    evidence: &GatewayEvidence,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let mut preamble = Vec::new();
    let node = authorize_node(tx, evidence, params, now_ms, false, &mut preamble)?;
    let epoch = runtime_lease_epoch(tx);
    let mut events = preamble;
    let object = obj(params)?;
    let requested = if object.contains_key("leaseId") || object.contains_key("fencingToken") {
        let id = req_str(object, "leaseId")?;
        validate_node_lease(tx, &node, id, opt_i64(object, "fencingToken", -1)?, now_ms)?;
        Some(id)
    } else {
        None
    };

    // Everything the node still believes it holds that the Runtime no longer
    // backs becomes a directive, so the worker stops cleanly instead of writing.
    let stale: Vec<(String, i64, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT r.lease_id,COALESCE(l.fencing_token,0),COALESCE(l.status,'missing') \
                 FROM remote_reservations r LEFT JOIN task_leases l ON l.lease_id=r.lease_id \
                 WHERE r.node_id=?1 AND r.state='held' \
                   AND (l.lease_id IS NULL OR l.status!='active' OR ?2 > l.expires_at_ms \
                        OR l.runtime_epoch != ?3) \
                 ORDER BY r.lease_id",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![node.node_id, now_ms, epoch], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    if !stale.is_empty() {
        release_node_leases(
            tx,
            &node.node_id,
            "heartbeat_fence",
            false,
            now_ms,
            &mut events,
        )?;
    }
    tx.execute(
        "UPDATE remote_nodes SET last_node_ping_ms=?1 WHERE node_id=?2",
        params![now_ms, node.node_id],
    )
    .map_err(tx_err)?;

    // Renewal rides on the heartbeat (the transport allowlist has no separate
    // renew method): a live, online channel extends the leases it holds, subject to
    // the same pause and budget rules as `lease.renew`.
    let renew = opt_bool(obj(params)?, "renew", true)?;
    let ttl = opt_i64(obj(params)?, "ttlMs", node.lease_ttl_ms)?;
    if !(1..=MAX_NODE_LEASE_TTL_MS).contains(&ttl) {
        return Err(invalid("ttlMs must be between 1 and 3600000"));
    }
    let mut renewed: Vec<Value> = Vec::new();
    let mut held_back = Vec::new();
    if renew && node.status().accepts_claims() {
        let rows: Vec<(String, String, String, String, i64)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT l.lease_id,l.task_id,l.swarm_id,l.member_id,l.fencing_token \
                     FROM remote_reservations r JOIN task_leases l ON l.lease_id=r.lease_id \
                     WHERE r.node_id=?1 AND r.state='held' AND l.status='active' \
                       AND l.runtime_epoch=?2 AND l.expires_at_ms>=?3 \
                     ORDER BY l.lease_id",
                )
                .map_err(internal)?;
            let rows = stmt
                .query_map(params![node.node_id, epoch, now_ms], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })
                .map_err(internal)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(internal)?;
            rows
        };
        for (lease_id, task_id, swarm_id, member_id, token) in rows {
            if requested.is_some_and(|id| id != lease_id) {
                continue;
            }
            let (swarm_state, budget, spent): (String, f64, f64) = tx
                .query_row(
                    "SELECT state,budget_cny,spent_cny FROM swarms WHERE id=?1",
                    params![swarm_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(internal)?;
            let task_pause: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM tasks WHERE id=?1 AND pause_requested_at_ms IS NOT NULL",
                    params![task_id],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if swarm_state == "pause_requested" || task_pause > 0 {
                held_back.push(json!({
                    "leaseId": lease_id, "reason": "pause_requested", "extended": false
                }));
                continue;
            }
            if budget > 0.0 && spent >= budget - 1e-9 {
                held_back.push(json!({
                    "leaseId": lease_id, "reason": "swarm_budget_exhausted", "extended": false
                }));
                continue;
            }
            let expires_at_ms = now_ms + ttl;
            tx.execute(
                "UPDATE task_leases SET expires_at_ms=?1 WHERE lease_id=?2",
                params![expires_at_ms, lease_id],
            )
            .map_err(tx_err)?;
            tx.execute(
                "UPDATE swarm_members SET last_heartbeat_ms=?1, updated_at_ms=?1 WHERE id=?2",
                params![now_ms, member_id],
            )
            .map_err(tx_err)?;
            renewed.push(json!({ "leaseId": lease_id, "expiresAtMs": expires_at_ms }));
            events.push(NewEvent::new(
                "lease.renewed",
                json!({
                    "swarmId": swarm_id,
                    "taskId": task_id,
                    "leaseId": lease_id,
                    "memberId": member_id,
                    "fencingToken": token,
                    "expiresAtMs": expires_at_ms,
                    "nodeId": node.node_id,
                    "remote": true,
                    "via": "heartbeat",
                }),
            ));
        }
    }

    let live: Vec<Value> = {
        let mut stmt = tx
            .prepare(
                "SELECT l.lease_id,l.fencing_token,l.task_id,l.expires_at_ms,l.status,t.status \
                 FROM remote_reservations r JOIN task_leases l ON l.lease_id=r.lease_id \
                 JOIN tasks t ON t.id=l.task_id \
                 WHERE r.node_id=?1 AND r.state='held' ORDER BY l.lease_id",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![node.node_id], |r| {
                Ok(json!({
                    "leaseId": r.get::<_, String>(0)?,
                    "fencingToken": r.get::<_, i64>(1)?,
                    "taskId": r.get::<_, String>(2)?,
                    "expiresAtMs": r.get::<_, i64>(3)?,
                    "leaseStatus": r.get::<_, String>(4)?,
                    "taskStatus": r.get::<_, String>(5)?,
                }))
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    let held = held_usage(tx, &node.node_id)?;
    Ok((
        json!({
            "nodeId": node.node_id,
            "atMs": now_ms,
            "status": node.status,
            "authority": "runtime",
            "generation": node.gateway_generation,
            "runtimeEpoch": epoch,
            "leases": live,
            "renewed": renewed,
            "renewSkipped": held_back,
            "capacity": {
                "claims": held.claims,
                "cpu": held.cpu,
                "memoryMb": held.memory_mb,
                "gpu": held.gpu,
                "reservedCny": round_cny(held.reserved_cny),
            },
            "directives": {
                "releaseLeases": stale.iter().map(|(lease_id, token, why)| json!({
                    "leaseId": lease_id, "fencingToken": token, "reason": why
                })).collect::<Vec<Value>>(),
                "stopWorkers": !stale.is_empty(),
                "drain": node.status == NodeStatus::Draining.as_str(),
                "acceptingNewWork": node.status().accepts_claims(),
            },
        }),
        events,
    ))
}

// ---------------------------------------------------------------------------
// Claim
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct MemberRow {
    member_id: String,
    role: String,
    status: String,
    capabilities: Vec<String>,
    allowed_dirs: Vec<String>,
    allowed_tools: Vec<String>,
    budget_cny: f64,
    spent_cny: f64,
}

#[derive(Debug, Clone)]
struct TaskRow {
    task_id: String,
    swarm_id: String,
    status: String,
    risk: String,
    attempt: i64,
    max_attempts: Option<i64>,
    budget_cny: f64,
    spent_cny: f64,
    required_capabilities: Vec<String>,
    required_dirs: Vec<String>,
    required_tools: Vec<String>,
    workspace_kind: String,
    lease_id: Option<String>,
    pause_requested: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct ClaimWeights {
    cpu: i64,
    memory_mb: i64,
    gpu: i64,
}

const TASK_SELECT: &str = "SELECT t.id,t.swarm_id,t.status,t.risk,t.attempt,t.max_attempts,\
     t.budget_cny,t.spent_cny,t.required_capabilities_json,t.required_dirs_json,\
     t.required_tools_json,t.workspace_kind,t.lease_id,t.pause_requested_at_ms FROM tasks t";

fn map_task(r: &rusqlite::Row<'_>) -> rusqlite::Result<TaskRow> {
    Ok(TaskRow {
        task_id: r.get(0)?,
        swarm_id: r.get(1)?,
        status: r.get(2)?,
        risk: r.get(3)?,
        attempt: r.get(4)?,
        max_attempts: r.get(5)?,
        budget_cny: r.get(6)?,
        spent_cny: r.get(7)?,
        required_capabilities: parse_list(&r.get::<_, String>(8)?),
        required_dirs: parse_list(&r.get::<_, String>(9)?),
        required_tools: parse_list(&r.get::<_, String>(10)?),
        workspace_kind: r.get(11)?,
        lease_id: r.get(12)?,
        pause_requested: r.get::<_, Option<i64>>(13)?.is_some(),
    })
}

fn bound_members(
    tx: &Transaction<'_>,
    node_id: &str,
    swarm_id: &str,
) -> Result<Vec<MemberRow>, RpcError> {
    let mut stmt = tx
        .prepare(
            "SELECT id,role,status,capabilities_json,allowed_dirs_json,allowed_tools_json,\
             budget_cny,spent_cny FROM swarm_members WHERE node_id=?1 AND swarm_id=?2 \
             ORDER BY created_at_ms ASC, id ASC",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![node_id, swarm_id], |r| {
            Ok(MemberRow {
                member_id: r.get(0)?,
                role: r.get(1)?,
                status: r.get(2)?,
                capabilities: parse_list(&r.get::<_, String>(3)?),
                allowed_dirs: parse_list(&r.get::<_, String>(4)?),
                allowed_tools: parse_list(&r.get::<_, String>(5)?),
                budget_cny: r.get(6)?,
                spent_cny: r.get(7)?,
            })
        })
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    Ok(rows)
}

fn dependency_satisfied(tx: &Transaction<'_>, task_id: &str) -> Result<bool, RpcError> {
    let unsatisfied: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_dependencies d JOIN tasks t ON t.id=d.depends_on_task_id \
             WHERE d.task_id=?1 AND (t.status != 'completed' OR EXISTS( \
               SELECT 1 FROM integration_queue q \
               WHERE q.task_id=d.depends_on_task_id AND q.status IN ('queued','integrating')))",
            params![task_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    Ok(unsatisfied == 0)
}

fn open_writer_on_task(tx: &Transaction<'_>, task_id: &str) -> Result<bool, RpcError> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_writers WHERE task_id=?1 AND ended_at_ms IS NULL) OR EXISTS(SELECT 1 FROM task_interrupts WHERE task_id=?1)",
        params![task_id],
        |r| r.get(0),
    )
    .map_err(internal)
}

fn blocked_ancestor(tx: &Transaction<'_>, swarm_id: &str) -> Result<bool, RpcError> {
    let blocked: i64 = tx
        .query_row(
            "WITH RECURSIVE anc(id) AS ( \
               SELECT parent_swarm_id FROM swarms WHERE id=?1 AND parent_swarm_id IS NOT NULL \
               UNION ALL \
               SELECT s.parent_swarm_id FROM swarms s JOIN anc a ON s.id=a.id \
               WHERE s.parent_swarm_id IS NOT NULL) \
             SELECT COUNT(*) FROM anc JOIN swarms p ON p.id=anc.id \
             WHERE p.state NOT IN ('running','created')",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    Ok(blocked > 0)
}

fn delegation_block(tx: &Transaction<'_>, swarm_id: &str, now_ms: i64) -> Result<bool, RpcError> {
    let blocked: i64 = tx
        .query_row(
            "WITH RECURSIVE lineage(id,depth) AS ( \
               SELECT ?1,0 \
               UNION ALL \
               SELECT s.parent_swarm_id,l.depth+1 FROM swarms s JOIN lineage l ON s.id=l.id \
               WHERE s.parent_swarm_id IS NOT NULL) \
             SELECT COUNT(*) FROM delegations d JOIN lineage l ON d.child_swarm_id=l.id \
             WHERE d.status NOT IN ('active','rework') \
                OR (d.deadline_at_ms IS NOT NULL AND d.deadline_at_ms <= ?2)",
            params![swarm_id, now_ms],
            |r| r.get(0),
        )
        .map_err(internal)?;
    Ok(blocked > 0)
}

fn global_capacity(tx: &Transaction<'_>) -> Result<(i64, i64), RpcError> {
    let limit: i64 = tx
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM runtime_meta WHERE key='global_max_concurrency'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .unwrap_or(0);
    let active: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE status='active'",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    Ok((limit, active))
}

/// Grants one claim: an existing task, to one member bound to this node, after the
/// full capability / directory / tool / sandbox / budget / capacity review that
/// local dispatch applies. Returns the lease id and its fencing token.
pub fn claim_task(
    tx: &Transaction<'_>,
    evidence: &GatewayEvidence,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let mut preamble = Vec::new();
    let mut node = authorize_node(tx, evidence, params, now_ms, true, &mut preamble)?;
    node.max_lease_cny =
        node.max_lease_cny
            .min(opt_f64(obj(params)?, "reserveCny", node.max_lease_cny)?);
    let object = obj(params)?;
    let wanted_member = opt_str(object, "memberId");
    let selected;
    let swarm_id = if object.contains_key("swarmId") {
        req_str(object, "swarmId")?
    } else {
        selected = tx
            .query_row(
                "SELECT m.swarm_id FROM swarm_members m JOIN swarms s ON s.id=m.swarm_id
             JOIN tasks t ON t.swarm_id=m.swarm_id WHERE m.node_id=?1 AND m.status='idle'
             AND (?2 IS NULL OR m.id=?2) AND s.state IN ('running','created')
             AND t.workspace_kind='general' AND t.status IN ('pending','ready','rework')
             ORDER BY t.priority DESC,t.created_at_ms,t.id LIMIT 1",
                params![node.node_id, wanted_member],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(internal)?;
        let Some(id) = selected.as_deref() else {
            return Ok((json!({"claimed":false}), preamble));
        };
        id
    };
    let wanted_task = opt_str(object, "taskId").map(str::to_string);
    let weights = ClaimWeights {
        cpu: non_negative(object, "cpu", node.cpu_cores.max(1))?.max(1),
        memory_mb: non_negative(object, "memoryMb", node.memory_mb)?,
        gpu: non_negative(object, "gpu", node.gpu_count)?,
    };

    let (swarm_state, swarm_budget, swarm_spent, max_concurrency, swarm_max_attempts) = {
        let row: Option<(String, f64, f64, i64, i64)> = tx
            .query_row(
                "SELECT state,budget_cny,spent_cny,max_concurrency,max_attempts \
                 FROM swarms WHERE id=?1",
                params![swarm_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .map_err(internal)?;
        let Some(row) = row else {
            return Err(not_found("swarm not found"));
        };
        row
    };
    if !matches!(swarm_state.as_str(), "running" | "created") {
        return Err(conflict(format!("swarm is {swarm_state}")));
    }
    if blocked_ancestor(tx, swarm_id)? {
        return Err(conflict("an ancestor swarm is not running"));
    }
    if delegation_block(tx, swarm_id, now_ms)? {
        return Err(conflict("the delegation lineage blocks new work"));
    }
    if swarm_budget > 0.0 && swarm_spent >= swarm_budget - 1e-9 {
        return Err(conflict("swarm budget exhausted"));
    }

    // Node ceilings, re-checked against the live admission so a tightened
    // allowlist bites immediately.
    let admission = AdmissionRow::load(tx, &node.identity)?
        .ok_or_else(|| forbidden("gateway identity is no longer admitted"))?;
    if !admission.active() {
        return Err(forbidden("the gateway admission was revoked"));
    }
    if admission.require_confined && !node.sandbox_enforced {
        return Err(conflict(
            "the admission requires OS-enforced confinement and the node does not report it",
        ));
    }
    if node.max_reserved_cny <= 0.0 || node.max_lease_cny <= 0.0 {
        return Err(conflict(
            "node has no spend authority (maxReservedCny / maxLeaseCny are 0); an operator must set the budget caps",
        ));
    }
    if node.max_concurrency <= 0 || node.cpu_cores <= 0 {
        return Err(conflict(
            "node declared no schedulable capacity (maxConcurrency / cpuCores are 0)",
        ));
    }
    let held = held_usage(tx, &node.node_id)?;
    if held.claims >= node.max_concurrency.min(admission.max_concurrency) {
        return Err(conflict(format!(
            "node concurrency exhausted ({}/{})",
            held.claims, node.max_concurrency
        )));
    }
    let node_spent = node_spent_cny(tx, &node.node_id)?;
    let node_headroom = node.max_reserved_cny - node_spent - held.reserved_cny;
    if node_headroom <= 1e-9 {
        return Err(conflict(format!(
            "node budget cap reached (spent {}, reserved {}, cap {})",
            round_cny(node_spent),
            round_cny(held.reserved_cny),
            round_cny(node.max_reserved_cny)
        )));
    }

    let mut members = bound_members(tx, &node.node_id, swarm_id)?;
    if let Some(id) = wanted_member {
        members.retain(|member| member.member_id == id);
    }
    if members.is_empty() {
        return Err(conflict(
            "no member of this swarm is bound to the node (create the worker member with nodeId first)",
        ));
    }

    // Swarm / global slots, computed like the local scheduler so a remote claim
    // consumes exactly the same capacity.
    let swarm_active: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if (max_concurrency - swarm_active).max(0) <= 0 {
        return Err(conflict(format!(
            "swarm concurrency limit reached ({swarm_active}/{max_concurrency})"
        )));
    }
    let (global_limit, global_active) = global_capacity(tx)?;
    if global_limit > 0 && global_active >= global_limit {
        return Err(conflict(format!(
            "global concurrency limit reached ({global_active}/{global_limit})"
        )));
    }

    let candidates: Vec<TaskRow> = match wanted_task.as_deref() {
        Some(task_id) => {
            let mut stmt = tx
                .prepare(&format!("{TASK_SELECT} WHERE t.id=?1"))
                .map_err(internal)?;
            let task = stmt
                .query_row(params![task_id], map_task)
                .optional()
                .map_err(internal)?
                .ok_or_else(|| not_found("task not found"))?;
            if task.swarm_id != swarm_id {
                return Err(conflict("task does not belong to this swarm"));
            }
            vec![task]
        }
        None => {
            let mut stmt = tx
                .prepare(&format!(
                    "{TASK_SELECT} WHERE t.swarm_id=?1 AND t.status IN ('pending','ready','rework') \
                     AND NOT EXISTS (SELECT 1 FROM task_writers w WHERE w.task_id=t.id \
                       AND w.ended_at_ms IS NULL) \
                     ORDER BY t.interactive DESC, t.priority DESC, t.created_at_ms ASC, t.id ASC \
                     LIMIT ?2"
                ))
                .map_err(internal)?;
            let rows = stmt
                .query_map(params![swarm_id, MAX_CLAIM_TASK_SCAN], map_task)
                .map_err(internal)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(internal)?;
            rows
        }
    };

    let mut reasons: Vec<Value> = Vec::new();
    for task in candidates {
        if let Err(error) = precheck_task(tx, swarm_max_attempts, &node, &task) {
            reasons.push(json!({
                "taskId": task.task_id,
                "code": error.code.as_str(),
                "reason": error.message,
            }));
            continue;
        }
        for member in &members {
            match try_grant_claim(
                tx,
                &node,
                &admission,
                &task,
                member,
                weights,
                swarm_budget,
                swarm_spent,
                now_ms,
            ) {
                Ok(outcome) => {
                    let (mut value, mut events) = outcome;
                    events.splice(0..0, preamble.drain(..));
                    if let Some(map) = value.as_object_mut() {
                        map.insert("nodeId".to_string(), json!(node.node_id));
                        map.insert("generation".to_string(), json!(node.gateway_generation));
                    }
                    return Ok((value, events));
                }
                // Any database failure after the first INSERT must abort this transaction.
                Err(error) if error.code != ErrorCode::Conflict => return Err(error),
                Err(error) => reasons.push(json!({
                    "taskId": task.task_id,
                    "memberId": member.member_id,
                    "code": error.code.as_str(),
                    "reason": error.message,
                })),
            }
        }
    }
    Ok((
        json!({
            "nodeId": node.node_id,
            "claimed": false,
            "swarmId": swarm_id,
            "reasons": reasons,
            "hint": "a remote claim needs an idle member bound to the node, a general-workspace task, capacity and budget headroom; local dispatch never takes node-bound members",
        }),
        preamble,
    ))
}

/// Task-level rules that hold regardless of which member would run it.
fn precheck_task(
    tx: &Transaction<'_>,
    swarm_max_attempts: i64,
    node: &NodeRow,
    task: &TaskRow,
) -> Result<(), RpcError> {
    if task.workspace_kind != "general" {
        return Err(conflict(format!(
            "task workspace_kind '{}' is not remote-capable in Phase 3 (Git worktree work stays on the coordinator)",
            task.workspace_kind
        )));
    }
    if !matches!(task.status.as_str(), "pending" | "ready" | "rework") {
        return Err(conflict(format!("task status is {}", task.status)));
    }
    if task.lease_id.is_some() {
        return Err(conflict("task already carries a lease id"));
    }
    let active: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE task_id=?1 AND status='active'",
            params![task.task_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if active > 0 {
        return Err(conflict("task already has an active lease"));
    }
    if open_writer_on_task(tx, &task.task_id)? {
        return Err(conflict(
            "task has a registered writer until its process stop is confirmed",
        ));
    }
    if task.pause_requested {
        return Err(conflict("task has a pending cooperative pause"));
    }
    if !dependency_satisfied(tx, &task.task_id)? {
        return Err(conflict("task dependencies are not satisfied"));
    }
    if task.budget_cny > 0.0 && task.spent_cny >= task.budget_cny - 1e-9 {
        return Err(conflict("task budget exhausted"));
    }
    let max_attempts = task.max_attempts.unwrap_or(swarm_max_attempts);
    if task.attempt >= max_attempts {
        return Err(conflict(format!(
            "attempt limit reached ({}/{max_attempts})",
            task.attempt
        )));
    }
    // Sandbox policy applies where the code actually runs.
    if task.risk == "high" && !node.sandbox_enforced {
        return Err(conflict(
            "high-risk task refused: the node does not report OS-enforced confinement",
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn try_grant_claim(
    tx: &Transaction<'_>,
    node: &NodeRow,
    admission: &AdmissionRow,
    task: &TaskRow,
    member: &MemberRow,
    weights: ClaimWeights,
    swarm_budget: f64,
    swarm_spent: f64,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    if member.role == "user" {
        return Err(conflict("member role 'user' cannot run swarm work"));
    }
    if member.status != "idle" {
        return Err(conflict(format!("member status is {}", member.status)));
    }
    if member.budget_cny > 0.0 && member.spent_cny >= member.budget_cny {
        return Err(conflict("member budget exhausted"));
    }
    // Capability / directory / tool policy: the same rules as local dispatch.
    let missing = missing_caps(&member.capabilities, &task.required_capabilities);
    if !missing.is_empty() {
        return Err(conflict(format!(
            "member lacks required capabilities: {missing:?}"
        )));
    }
    for dir in &task.required_dirs {
        if !dir_allowed(&member.allowed_dirs, dir) {
            return Err(conflict(format!(
                "member has no grant for directory {dir:?}"
            )));
        }
        if !dir_allowed(&admission.allowed_dirs, dir) {
            return Err(conflict(format!(
                "operator admission has no grant for directory {dir:?}"
            )));
        }
    }
    for tool in &task.required_tools {
        if !tool_granted(&member.allowed_tools, tool) {
            return Err(conflict(format!("member has no grant for tool {tool:?}")));
        }
    }
    // The node's own grants must cover the task too, otherwise the worker could
    // not do the work even though the member row says it may.
    let node_missing = missing_caps(&node.capabilities, &task.required_capabilities);
    if !node_missing.is_empty() {
        return Err(conflict(format!(
            "node lacks required capabilities: {node_missing:?}"
        )));
    }
    for dir in &task.required_dirs {
        if !dir_allowed(&node.allowed_dirs, dir) {
            return Err(conflict(format!(
                "node admission has no directory grant for {dir:?}"
            )));
        }
    }
    for tool in &task.required_tools {
        if !tool_granted(&node.allowed_tools, tool) {
            return Err(conflict(format!(
                "node admission has no tool grant for {tool:?}"
            )));
        }
    }
    // Worker hints may reserve extra capacity but cannot shrink task demand.
    let mut weights = weights;
    let (cpu, memory, gpu): (i64, i64, i64) = tx
        .query_row(
            "SELECT cpu,memory_mb,gpu FROM tasks WHERE id=?1",
            [&task.task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(internal)?;
    weights.cpu = weights.cpu.max(cpu);
    weights.memory_mb = weights.memory_mb.max(memory);
    weights.gpu = weights.gpu.max(gpu);
    let held = held_usage(tx, &node.node_id)?;
    if held.cpu + weights.cpu > node.cpu_cores {
        return Err(conflict(format!(
            "node CPU capacity exhausted ({}/{})",
            held.cpu, node.cpu_cores
        )));
    }
    if held.memory_mb + weights.memory_mb > node.memory_mb {
        return Err(conflict(format!(
            "node memory capacity exhausted ({}/{})",
            held.memory_mb, node.memory_mb
        )));
    }
    if held.gpu + weights.gpu > node.gpu_count {
        return Err(conflict(format!(
            "node GPU capacity exhausted ({}/{})",
            held.gpu, node.gpu_count
        )));
    }

    // Budget: reserve the smallest of the per-claim ceiling and every headroom
    // that exists; refuse rather than hand out authority with no cap.
    let mut reserve = node.max_lease_cny.min(admission.max_lease_cny);
    reserve =
        reserve.min(node.max_reserved_cny - node_spent_cny(tx, &node.node_id)? - held.reserved_cny);
    if task.budget_cny > 0.0 {
        reserve = reserve.min(task.budget_cny - task.spent_cny);
    }
    if member.budget_cny > 0.0 {
        reserve = reserve.min(member.budget_cny - member.spent_cny);
    }
    if swarm_budget > 0.0 {
        let reserved: f64 = tx.query_row(
            "SELECT COALESCE(SUM(amount_cny),0.0) FROM remote_reservations WHERE swarm_id=?1 AND state='held'",
            [&task.swarm_id], |r| r.get(0),
        ).map_err(internal)?;
        reserve = reserve.min(swarm_budget - swarm_spent - reserved);
    }
    let reserve = round_cny(reserve.max(0.0));
    if reserve <= 0.0 {
        return Err(conflict(
            "no budget could be reserved inside the node's per-claim cap and the remaining headroom",
        ));
    }

    let new_attempt = task.attempt + 1;
    let next_token: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(fencing_token),0)+1 FROM task_leases",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let lease_id = format!("l-{}", uuid_v4());
    let expires_at_ms = now_ms + node.lease_ttl_ms;
    tx.execute(
        "INSERT INTO task_leases(lease_id,task_id,swarm_id,member_id,attempt,fencing_token,\
         expires_at_ms,status,created_at_ms,last_progress_at_ms,runtime_epoch) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,'active',?8,?8,?9)",
        params![
            lease_id,
            task.task_id,
            task.swarm_id,
            member.member_id,
            new_attempt,
            next_token,
            expires_at_ms,
            now_ms,
            runtime_lease_epoch(tx)
        ],
    )
    .map_err(tx_err)?;
    tx.execute(
        "INSERT INTO task_attempts(task_id,member_id,attempt,reason,model,started_at_ms) \
         VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            task.task_id,
            member.member_id,
            new_attempt,
            if task.attempt == 0 {
                "initial"
            } else {
                "retry"
            },
            format!("remote:{}", node.node_id),
            now_ms
        ],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE tasks SET status='assigned', assignee_member_id=?1, attempt=?2, lease_id=?3, \
         updated_at_ms=?4 WHERE id=?5",
        params![
            member.member_id,
            new_attempt,
            lease_id,
            now_ms,
            task.task_id
        ],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarm_members SET status='busy', updated_at_ms=?1 WHERE id=?2",
        params![now_ms, member.member_id],
    )
    .map_err(tx_err)?;
    let reservation_id = format!("r-{}", uuid_v4());
    tx.execute(
        "INSERT INTO remote_reservations(reservation_id,node_id,lease_id,swarm_id,task_id,member_id,\
         gateway_generation,cpu,memory_mb,gpu,amount_cny,state,created_at_ms) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'held',?12)",
        params![
            reservation_id,
            node.node_id,
            lease_id,
            task.swarm_id,
            task.task_id,
            member.member_id,
            node.gateway_generation,
            weights.cpu,
            weights.memory_mb,
            weights.gpu,
            reserve,
            now_ms
        ],
    )
    .map_err(tx_err)?;

    let events = vec![
        // The same assignment record the local scheduler emits, so the
        // coordinator, dashboard and acceptance views see one shape.
        NewEvent::new(
            "task.assigned",
            json!({
                "swarmId": task.swarm_id,
                "taskId": task.task_id,
                "memberId": member.member_id,
                "leaseId": lease_id,
                "fencingToken": next_token,
                "attempt": new_attempt,
                "expiresAtMs": expires_at_ms,
                "nodeId": node.node_id,
                "remote": true,
            }),
        ),
        NewEvent::new(
            "node.lease.granted",
            json!({
                "nodeId": node.node_id,
                "nodeIdentity": node.identity,
                "leaseId": lease_id,
                "taskId": task.task_id,
                "swarmId": task.swarm_id,
                "memberId": member.member_id,
                "attempt": new_attempt,
                "fencingToken": next_token,
                "expiresAtMs": expires_at_ms,
                "reservationId": reservation_id,
                "reservedCny": reserve,
                "cpu": weights.cpu,
                "memoryMb": weights.memory_mb,
                "gpu": weights.gpu,
                "generation": node.gateway_generation,
                "leaseTtlMs": node.lease_ttl_ms,
            }),
        ),
    ];
    Ok((
        json!({
            "claimed": true,
            "leaseId": lease_id,
            "fencingToken": next_token,
            "attempt": new_attempt,
            "expiresAtMs": expires_at_ms,
            "reservationId": reservation_id,
            "reservedCny": reserve,
            "task": {
                "taskId": task.task_id,
                "swarmId": task.swarm_id,
                "memberId": member.member_id,
                "workspaceKind": task.workspace_kind,
                "risk": task.risk,
                "requiredCapabilities": task.required_capabilities,
                "requiredDirs": task.required_dirs,
                "requiredTools": task.required_tools,
            },
            "worker": {
                "renewBeforeMs": ((node.lease_ttl_ms - node.lease_ttl_ms / 4).max(1000)),
                "heartbeatMethod": "node.heartbeat",
                "releaseMethod": "node.release",
                "workMethods": [
                    "worker.writerBegin",
                    "task.progress",
                    "deliverable.add",
                    "task.complete",
                    "task.fail",
                    "worker.writerEnd"
                ],
                "noLocalPaths": true,
            },
        }),
        events,
    ))
}

// ---------------------------------------------------------------------------
// Renew / release
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct LeaseRow {
    lease_id: String,
    swarm_id: String,
    task_id: String,
    member_id: String,
    attempt: i64,
    fencing_token: i64,
    expires_at_ms: i64,
    status: String,
    runtime_epoch: i64,
}

fn load_lease(tx: &Transaction<'_>, lease_id: &str) -> Result<Option<LeaseRow>, RpcError> {
    tx.query_row(
        "SELECT lease_id,swarm_id,task_id,member_id,attempt,fencing_token,expires_at_ms,status,\
         runtime_epoch FROM task_leases WHERE lease_id=?1",
        params![lease_id],
        |r| {
            Ok(LeaseRow {
                lease_id: r.get(0)?,
                swarm_id: r.get(1)?,
                task_id: r.get(2)?,
                member_id: r.get(3)?,
                attempt: r.get(4)?,
                fencing_token: r.get(5)?,
                expires_at_ms: r.get(6)?,
                status: r.get(7)?,
                runtime_epoch: r.get(8)?,
            })
        },
    )
    .optional()
    .map_err(internal)
}

/// Lease check for a node call: the fencing rules of `collab::validate_lease`
/// (status, token, runtime epoch, expiry, swarm state) plus the node binding and
/// the reservation's gateway generation.
fn validate_node_lease(
    tx: &Transaction<'_>,
    node: &NodeRow,
    lease_id: &str,
    fencing_token: i64,
    now_ms: i64,
) -> Result<LeaseRow, RpcError> {
    let lease = load_lease(tx, lease_id)?.ok_or_else(|| not_found("lease not found"))?;
    if lease.status != "active" {
        return Err(conflict("lease is no longer active"));
    }
    if lease.fencing_token != fencing_token {
        return Err(conflict("stale lease fencing token"));
    }
    if lease.runtime_epoch != runtime_lease_epoch(tx) {
        return Err(conflict("stale runtime epoch lease; acquire a new lease"));
    }
    if now_ms > lease.expires_at_ms {
        return Err(conflict("lease expired"));
    }
    let bound: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM swarm_members WHERE id=?1 AND node_id=?2",
            params![lease.member_id, node.node_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if bound == 0 {
        return Err(conflict("lease member is not bound to this node"));
    }
    let held_here: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM remote_reservations WHERE lease_id=?1 AND state='held' \
             AND gateway_generation=?2",
            params![lease_id, node.gateway_generation],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if held_here == 0 {
        return Err(conflict(
            "no reservation for this lease in the current gateway session generation",
        ));
    }
    let swarm_state: String = tx
        .query_row(
            "SELECT state FROM swarms WHERE id=?1",
            params![lease.swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if matches!(swarm_state.as_str(), "paused" | "cancelled") {
        return Err(conflict(format!("swarm is {swarm_state}")));
    }
    Ok(lease)
}

/// Extends a remote claim. Identical pause semantics to `lease.renew`: a pending
/// cooperative pause stops the extension of write authority without shortening
/// what was already granted.
pub fn renew_claim(
    tx: &Transaction<'_>,
    evidence: &GatewayEvidence,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let mut preamble = Vec::new();
    let node = authorize_node(tx, evidence, params, now_ms, false, &mut preamble)?;
    let object = obj(params)?;
    let lease_id = req_str(object, "leaseId")?;
    let token = opt_i64(object, "fencingToken", -1)?;
    let lease = validate_node_lease(tx, &node, lease_id, token, now_ms)?;
    let ttl = opt_i64(object, "ttlMs", node.lease_ttl_ms)?;
    if !(1..=MAX_NODE_LEASE_TTL_MS).contains(&ttl) {
        return Err(invalid("ttlMs must be between 1 and 3600000"));
    }
    let (swarm_state, swarm_budget, swarm_spent): (String, f64, f64) = tx
        .query_row(
            "SELECT state,budget_cny,spent_cny FROM swarms WHERE id=?1",
            params![lease.swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(internal)?;
    if swarm_budget > 0.0 && swarm_spent >= swarm_budget - 1e-9 {
        return Err(conflict(
            "swarm budget exhausted; lease will not be renewed",
        ));
    }
    let task_pause: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE id=?1 AND pause_requested_at_ms IS NOT NULL",
            params![lease.task_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    tx.execute(
        "UPDATE remote_nodes SET last_node_ping_ms=?1 WHERE node_id=?2",
        params![now_ms, node.node_id],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarm_members SET last_heartbeat_ms=?1, updated_at_ms=?1 WHERE id=?2",
        params![now_ms, lease.member_id],
    )
    .map_err(tx_err)?;
    if swarm_state == "pause_requested" || task_pause > 0 {
        return Ok((
            json!({
                "leaseId": lease.lease_id,
                "expiresAtMs": lease.expires_at_ms,
                "pauseRequested": true,
                "swarmState": swarm_state,
                "taskId": lease.task_id,
                "nodeId": node.node_id,
            }),
            preamble,
        ));
    }
    let expires_at_ms = now_ms + ttl;
    tx.execute(
        "UPDATE task_leases SET expires_at_ms=?1 WHERE lease_id=?2",
        params![expires_at_ms, lease_id],
    )
    .map_err(tx_err)?;
    preamble.push(NewEvent::new(
        "lease.renewed",
        json!({
            "swarmId": lease.swarm_id,
            "taskId": lease.task_id,
            "leaseId": lease_id,
            "memberId": lease.member_id,
            "fencingToken": lease.fencing_token,
            "expiresAtMs": expires_at_ms,
            "nodeId": node.node_id,
            "remote": true,
        }),
    ));
    Ok((
        json!({
            "leaseId": lease_id,
            "expiresAtMs": expires_at_ms,
            "nodeId": node.node_id,
            "generation": node.gateway_generation,
        }),
        preamble,
    ))
}

/// Voluntary release by the node. The lease and its reservation always go; the
/// writer registration is closed by the worker's own `worker.writerEnd` (on the
/// node-facing allowlist) or by a later gateway confirmation, and `endWriter`
/// covers a node that already knows its process stopped.
pub fn release_claim(
    tx: &Transaction<'_>,
    evidence: &GatewayEvidence,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let mut events = Vec::new();
    let node = authorize_node(tx, evidence, params, now_ms, false, &mut events)?;
    let object = obj(params)?;
    let lease_id = req_str(object, "leaseId")?;
    let token = opt_i64(object, "fencingToken", -1)?;
    let reason = {
        let raw = bounded_label(object, "reason")?;
        if raw.is_empty() {
            "node_released".to_string()
        } else {
            raw
        }
    };
    let end_writer = opt_bool(object, "endWriter", false)?;
    let lease = match validate_node_lease(tx, &node, lease_id, token, now_ms) {
        Ok(lease) => lease,
        Err(error) if matches!(error.code, ErrorCode::NotFound | ErrorCode::Conflict) => {
            // Idempotent: the Runtime already fenced this lease.
            release_reservation(tx, lease_id, "already_released", now_ms, &mut events)?;
            return Ok((
                json!({
                    "leaseId": lease_id,
                    "released": false,
                    "alreadyReleased": true,
                    "reason": error.message,
                }),
                events,
            ));
        }
        Err(error) => return Err(error),
    };
    end_lease(tx, lease_id, "released", now_ms)?;
    release_reservation(tx, lease_id, &reason, now_ms, &mut events)?;
    if end_writer {
        force_end_writers_for_lease(tx, lease_id, &reason, now_ms, &mut events)?;
    }
    let (attempt, max_attempts): (i64, i64) = tx
        .query_row(
            "SELECT t.attempt, COALESCE(t.max_attempts, s.max_attempts) FROM tasks t \
             JOIN swarms s ON s.id=t.swarm_id WHERE t.id=?1",
            params![lease.task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(tx_err)?;
    let exhausted = attempt >= max_attempts;
    tx.execute(
        "UPDATE task_attempts SET ended_at_ms=?1, result='released' \
         WHERE task_id=?2 AND attempt=?3 AND ended_at_ms IS NULL",
        params![now_ms, lease.task_id, lease.attempt],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE tasks SET status=?1, assignee_member_id=NULL, lease_id=NULL, updated_at_ms=?2 \
         WHERE id=?3",
        params![
            if exhausted { "paused" } else { "rework" },
            now_ms,
            lease.task_id
        ],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarm_members SET status='idle', updated_at_ms=?1 WHERE id=?2 AND status='busy'",
        params![now_ms, lease.member_id],
    )
    .map_err(tx_err)?;
    events.push(NewEvent::new(
        "node.lease.released",
        json!({
            "nodeId": node.node_id,
            "leaseId": lease_id,
            "taskId": lease.task_id,
            "swarmId": lease.swarm_id,
            "memberId": lease.member_id,
            "reason": reason,
            "by": "node",
            "atMs": now_ms,
        }),
    ));
    // Normal coordinator reassignment, same scheduler the local paths use.
    crate::collab::schedule_swarm(tx, &lease.swarm_id, now_ms, &mut events)?;
    Ok((
        json!({
            "leaseId": lease_id,
            "released": true,
            "taskId": lease.task_id,
            "status": if exhausted { "paused" } else { "rework" },
            "reason": reason,
        }),
        events,
    ))
}

// ---------------------------------------------------------------------------
// Operator lifecycle control
// ---------------------------------------------------------------------------

pub fn drain_node(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let node_id = req_str(object, "nodeId")?;
    let node = tx
        .node_by_id(node_id)?
        .ok_or_else(|| not_found("node not found"))?;
    if !matches!(node.status(), NodeStatus::Online | NodeStatus::Registered) {
        return Err(conflict(format!(
            "cannot drain a node in status {}",
            node.status
        )));
    }
    let reason = bounded_label(object, "reason")?;
    let mut events = Vec::new();
    set_node_status(
        tx,
        node_id,
        NodeStatus::Draining,
        "operator",
        &reason,
        now_ms,
        &mut events,
    )?;
    Ok((
        json!({ "nodeId": node_id, "status": NodeStatus::Draining.as_str() }),
        events,
    ))
}

/// Suspends a node: no new claims, and what it holds is released without waiting
/// for expiry. Writers are not force-closed (no stop confirmation), so blocked
/// tasks stay protected against a double writer.
pub fn suspend_node(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let node_id = req_str(object, "nodeId")?;
    let node = tx
        .node_by_id(node_id)?
        .ok_or_else(|| not_found("node not found"))?;
    if node.status() == NodeStatus::Revoked {
        return Err(conflict("node is revoked; re-admit the identity first"));
    }
    let reason = bounded_label(object, "reason")?;
    let mut events = Vec::new();
    let released =
        release_node_leases(tx, node_id, "operator_suspend", false, now_ms, &mut events)?;
    set_node_status(
        tx,
        node_id,
        NodeStatus::Suspended,
        "operator",
        &reason,
        now_ms,
        &mut events,
    )?;
    Ok((
        json!({
            "nodeId": node_id,
            "status": NodeStatus::Suspended.as_str(),
            "releasedLeases": released,
        }),
        events,
    ))
}

pub fn resume_node(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let node_id = req_str(object, "nodeId")?;
    let node = tx
        .node_by_id(node_id)?
        .ok_or_else(|| not_found("node not found"))?;
    if !matches!(node.status(), NodeStatus::Suspended | NodeStatus::Stale) {
        return Err(conflict(format!(
            "cannot resume a node in status {}",
            node.status
        )));
    }
    let fresh = node
        .silence_ms(now_ms)
        .map(|silence| silence <= node.timeout_ms)
        .unwrap_or(false);
    let target = if fresh {
        NodeStatus::Online
    } else {
        NodeStatus::Registered
    };
    let reason = bounded_label(object, "reason")?;
    let mut events = Vec::new();
    set_node_status(
        tx,
        node_id,
        target,
        "operator",
        &reason,
        now_ms,
        &mut events,
    )?;
    Ok((
        json!({
            "nodeId": node_id,
            "status": target.as_str(),
            "note": if fresh {
                "the gateway still observes this channel; claims resume"
            } else {
                "no fresh gateway observation; the adapter must re-register before claims resume"
            },
        }),
        events,
    ))
}

/// Terminal revoke: releases what the node holds, marks it revoked and revokes the
/// admission, so the same channel cannot simply register again.
pub fn revoke_node(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let node_id = req_str(object, "nodeId")?;
    let node = tx
        .node_by_id(node_id)?
        .ok_or_else(|| not_found("node not found"))?;
    let reason = bounded_label(object, "reason")?;
    let mut events = Vec::new();
    let released = release_node_leases(tx, node_id, "node_revoked", true, now_ms, &mut events)?;
    tx.execute(
        "UPDATE remote_node_admissions SET revoked_at_ms=?1 WHERE identity=?2 AND revoked_at_ms IS NULL",
        params![now_ms, node.identity],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarm_members SET status='idle', updated_at_ms=?1 WHERE node_id=?2 AND status='busy'",
        params![now_ms, node_id],
    )
    .map_err(tx_err)?;
    set_node_status(
        tx,
        node_id,
        NodeStatus::Revoked,
        "operator",
        &reason,
        now_ms,
        &mut events,
    )?;
    events.push(NewEvent::new(
        "node.revoked",
        json!({
            "nodeId": node_id,
            "nodeIdentity": node.identity,
            "releasedLeases": released,
            "reason": reason,
            "by": opt_str(object, "by").unwrap_or("user"),
            "atMs": now_ms,
        }),
    ));
    Ok((
        json!({ "nodeId": node_id, "status": NodeStatus::Revoked.as_str() }),
        events,
    ))
}

/// Removes a node row entirely. Legal only when nothing is held, so the history of
/// a busy node cannot be erased from under its leases.
pub fn unregister_node(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let node_id = req_str(object, "nodeId")?;
    let node = tx
        .node_by_id(node_id)?
        .ok_or_else(|| not_found("node not found"))?;
    let held = held_usage(tx, node_id)?;
    if held.claims > 0 {
        return Err(conflict(
            "node still holds reservations; disconnect or revoke it first",
        ));
    }
    let members: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM swarm_members WHERE node_id=?1",
            params![node_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    tx.execute(
        "DELETE FROM remote_reservations WHERE node_id=?1",
        params![node_id],
    )
    .map_err(tx_err)?;
    tx.execute(
        "DELETE FROM remote_nodes WHERE node_id=?1",
        params![node_id],
    )
    .map_err(tx_err)?;
    let events = vec![NewEvent::new(
        "node.unregistered",
        json!({
            "nodeId": node_id,
            "nodeIdentity": node.identity,
            "unboundMembers": members,
            "by": opt_str(object, "by").unwrap_or("user"),
            "atMs": now_ms,
        }),
    )];
    Ok((
        json!({ "nodeId": node_id, "removed": true, "unboundMembers": members }),
        events,
    ))
}

// ---------------------------------------------------------------------------
// Recovery primitives
// ---------------------------------------------------------------------------

fn end_lease(
    tx: &Transaction<'_>,
    lease_id: &str,
    status: &str,
    now_ms: i64,
) -> Result<(), RpcError> {
    tx.execute(
        "UPDATE task_leases SET status=?1, ended_at_ms=?2 WHERE lease_id=?3 AND status='active'",
        params![status, now_ms, lease_id],
    )
    .map_err(tx_err)?;
    Ok(())
}

fn release_reservation(
    tx: &Transaction<'_>,
    lease_id: &str,
    reason: &str,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<usize, RpcError> {
    let released = tx
        .execute(
            "UPDATE remote_reservations SET state='released', released_at_ms=?1, release_reason=?2 \
             WHERE lease_id=?3 AND state='held'",
            params![now_ms, reason, lease_id],
        )
        .map_err(tx_err)?;
    if released > 0 {
        events.push(NewEvent::new(
            "node.capacity.released",
            json!({ "leaseId": lease_id, "reason": reason, "atMs": now_ms }),
        ));
    }
    Ok(released)
}

/// Force-closes the writer registrations tied to a lease. Only legal once the
/// worker's execution is confirmed stopped (gateway session closed, node revoked,
/// or the node itself said so): until then the task stays blocked rather than risk
/// a second writer.
fn force_end_writers_for_lease(
    tx: &Transaction<'_>,
    lease_id: &str,
    reason: &str,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<usize, RpcError> {
    let ids: Vec<String> = {
        let mut stmt = tx
            .prepare(
                "SELECT writer_id FROM task_writers WHERE lease_id=?1 AND ended_at_ms IS NULL \
                 ORDER BY writer_id",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![lease_id], |r| r.get::<_, String>(0))
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    for writer_id in &ids {
        tx.execute(
            "UPDATE task_writers SET ended_at_ms=?1 WHERE writer_id=?2 AND ended_at_ms IS NULL",
            params![now_ms, writer_id],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "worker.writer_forced",
            json!({
                "writerId": writer_id,
                "leaseId": lease_id,
                "reason": reason,
                "authority": "runtime",
                "note": "the gateway confirmed the remote session closed, so its forced-command process tree is gone",
            }),
        ));
    }
    Ok(ids.len())
}

/// The single disconnect / expiry recovery path: revoke the node's leases, free the
/// capacity and budget holds, return the tasks to the coordinator's queue and let
/// the normal scheduler reassign them.
pub fn release_node_leases(
    tx: &Transaction<'_>,
    node_id: &str,
    reason: &str,
    confirm_stopped: bool,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<usize, RpcError> {
    let rows: Vec<(String, String, String, String, i64, i64)> = {
        let mut stmt = tx
            .prepare(
                "SELECT r.lease_id,l.task_id,l.swarm_id,l.member_id,l.attempt,l.fencing_token \
                 FROM remote_reservations r JOIN task_leases l ON l.lease_id=r.lease_id \
                 WHERE r.node_id=?1 AND r.state='held' AND l.status='active' \
                 ORDER BY r.lease_id",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![node_id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    let mut swarms: BTreeSet<String> = BTreeSet::new();
    for (lease_id, task_id, swarm_id, member_id, attempt, fencing_token) in &rows {
        end_lease(tx, lease_id, "revoked", now_ms)?;
        release_reservation(tx, lease_id, reason, now_ms, events)?;
        if confirm_stopped {
            force_end_writers_for_lease(tx, lease_id, reason, now_ms, events)?;
        }
        let max_attempts: i64 = tx
            .query_row(
                "SELECT COALESCE(t.max_attempts, s.max_attempts) FROM tasks t \
                 JOIN swarms s ON s.id=t.swarm_id WHERE t.id=?1",
                params![task_id],
                |r| r.get(0),
            )
            .unwrap_or(1);
        let exhausted = *attempt >= max_attempts;
        tx.execute(
            "UPDATE task_attempts SET ended_at_ms=?1, result=?2 \
             WHERE task_id=?3 AND attempt=?4 AND ended_at_ms IS NULL",
            params![now_ms, format!("node_{reason}"), task_id, attempt],
        )
        .map_err(tx_err)?;
        tx.execute(
            "UPDATE tasks SET status=?1, assignee_member_id=NULL, lease_id=NULL, updated_at_ms=?2 \
             WHERE id=?3",
            params![if exhausted { "paused" } else { "rework" }, now_ms, task_id],
        )
        .map_err(tx_err)?;
        let still_busy: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM task_leases WHERE member_id=?1 AND status='active'",
                params![member_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if still_busy == 0 {
            tx.execute(
                "UPDATE swarm_members SET status='idle', updated_at_ms=?1 WHERE id=?2 AND status='busy'",
                params![now_ms, member_id],
            )
            .map_err(tx_err)?;
        }
        events.push(NewEvent::new(
            "node.lease.fenced",
            json!({
                "nodeId": node_id,
                "leaseId": lease_id,
                "taskId": task_id,
                "swarmId": swarm_id,
                "memberId": member_id,
                "attempt": attempt,
                "fencingToken": fencing_token,
                "reason": reason,
                "exhausted": exhausted,
                "writersClosed": confirm_stopped,
                "taskStatus": if exhausted { "paused" } else { "rework" },
                "atMs": now_ms,
            }),
        ));
        swarms.insert(swarm_id.clone());
    }
    // Free reservations whose lease died on another path (complete, fail,
    // takeover, pause, epoch bump): this keeps capacity and budget honest.
    reconcile_reservations(tx, now_ms, events)?;
    if !confirm_stopped && !rows.is_empty() {
        // Still-blocked tasks get an explicit reason instead of vanishing from
        // dispatch silently.
        let blocked: Vec<(String, String, String)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT t.id,t.swarm_id,w.writer_id FROM tasks t \
                     JOIN task_writers w ON w.task_id=t.id AND w.ended_at_ms IS NULL \
                     WHERE t.status='rework' ORDER BY t.id",
                )
                .map_err(internal)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(internal)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(internal)?;
            rows
        };
        for (task_id, swarm_id, writer_id) in blocked {
            events.push(NewEvent::new(
                "task.reassign_blocked",
                json!({
                    "swarmId": swarm_id,
                    "taskId": task_id,
                    "writerId": writer_id,
                    "reason": format!("node release without a stop confirmation ({reason})"),
                    "hint": "re-dispatch happens when worker.writerEnd lands or the gateway confirms the session closed",
                }),
            ));
            swarms.insert(swarm_id);
        }
    }
    for swarm_id in &swarms {
        crate::collab::schedule_swarm(tx, swarm_id, now_ms, events)?;
    }
    Ok(rows.len())
}

/// Frees held reservations that no longer back an active lease. This is what makes
/// every non-remote termination path release remote capacity and budget.
pub fn reconcile_reservations(
    tx: &Transaction<'_>,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<usize, RpcError> {
    let orphans: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT reservation_id,lease_id FROM remote_reservations r \
                 WHERE r.state='held' AND NOT EXISTS(SELECT 1 FROM task_leases l \
                   WHERE l.lease_id=r.lease_id AND l.status='active') ORDER BY reservation_id",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    for (reservation_id, lease_id) in &orphans {
        tx.execute(
            "UPDATE remote_reservations SET state='released', released_at_ms=?1, \
             release_reason='lease_no_longer_active' WHERE reservation_id=?2 AND state='held'",
            params![now_ms, reservation_id],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "node.capacity.released",
            json!({
                "reservationId": reservation_id,
                "leaseId": lease_id,
                "reason": "lease_no_longer_active",
                "atMs": now_ms,
            }),
        ));
    }
    Ok(orphans.len())
}

/// Boot hook: after a restart the Runtime holds no authenticated channel, so no
/// node may act on authority granted before it. Call right after
/// `collab::begin_runtime_lease_epoch` (which already revoked the leases): this
/// frees the capacity, closes the remote writers (their forced-command processes
/// died with the connection) and parks the node rows until the adapter
/// re-registers.
pub fn invalidate_gateway_sessions(
    tx: &Transaction<'_>,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<usize, RpcError> {
    if !has_remote_schema(tx) {
        return Ok(0);
    }
    let ids: Vec<String> = {
        let mut stmt = tx
            .prepare(
                "SELECT node_id FROM remote_nodes \
                 WHERE status IN ('online','draining','stale') ORDER BY node_id",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    let mut released = 0usize;
    for node_id in &ids {
        let leases: Vec<String> = {
            let mut stmt = tx
                .prepare(
                    "SELECT lease_id FROM remote_reservations WHERE node_id=?1 AND state='held' \
                     ORDER BY lease_id",
                )
                .map_err(internal)?;
            let rows = stmt
                .query_map(params![node_id], |r| r.get::<_, String>(0))
                .map_err(internal)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(internal)?;
            rows
        };
        for lease_id in &leases {
            force_end_writers_for_lease(tx, lease_id, "runtime_restart", now_ms, events)?;
        }
        released += leases.len();
        tx.execute(
            "UPDATE remote_nodes SET status='offline',status_reason='runtime_restart',\
             status_changed_at_ms=?1,last_seen_ms=NULL,gateway_session_id=NULL,updated_at_ms=?1 \
             WHERE node_id=?2",
            params![now_ms, node_id],
        )
        .map_err(tx_err)?;
        let members: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM swarm_members WHERE node_id=?1 AND status='busy'",
                params![node_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if members > 0 {
            tx.execute(
                "UPDATE swarm_members SET status='idle', updated_at_ms=?1 WHERE node_id=?2 AND status='busy'",
                params![now_ms, node_id],
            )
            .map_err(tx_err)?;
        }
    }
    reconcile_reservations(tx, now_ms, events)?;
    if !ids.is_empty() {
        events.push(NewEvent::new(
            "node.boot_sessions_invalidated",
            json!({
                "nodes": ids.len(),
                "releasedReservations": released,
                "authority": "runtime",
                "reason": "a restart drops every authenticated channel and the remote processes that came with it",
                "atMs": now_ms,
            }),
        ));
    }
    Ok(ids.len())
}

/// Periodic recovery pass: call from the Engine sweep inside the same transaction
/// as the lease sweep. Liveness comes only from the gateway's recorded
/// observation; a quiet node is fenced, but its writers are not force-closed
/// until the adapter confirms the session is gone.
pub fn sweep_remote_nodes(
    tx: &Transaction<'_>,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<usize, RpcError> {
    if !has_remote_schema(tx) {
        return Ok(0);
    }
    let mut transitions = 0usize;
    let candidates: Vec<(String, String, i64, Option<i64>, i64)> = {
        let mut stmt = tx
            .prepare(
                "SELECT n.node_id,n.status,n.timeout_ms,n.last_seen_ms, \
                   (SELECT COUNT(*) FROM remote_node_admissions a WHERE a.identity=n.identity \
                     AND a.revoked_at_ms IS NULL) \
                 FROM remote_nodes n WHERE n.status IN ('online','draining','stale') \
                 ORDER BY n.node_id",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    for (node_id, status, timeout_ms, last_seen, admitted) in candidates {
        if admitted == 0 {
            release_node_leases(tx, &node_id, "admission_revoked", false, now_ms, events)?;
            set_node_status(
                tx,
                &node_id,
                NodeStatus::Suspended,
                "runtime",
                "admission_revoked",
                now_ms,
                events,
            )?;
            transitions += 1;
            continue;
        }
        let Some(silence) = last_seen.map(|seen| now_ms.saturating_sub(seen).max(0)) else {
            if status != NodeStatus::Registered.as_str() {
                release_node_leases(
                    tx,
                    &node_id,
                    "no_gateway_observation",
                    false,
                    now_ms,
                    events,
                )?;
                set_node_status(
                    tx,
                    &node_id,
                    NodeStatus::Stale,
                    "runtime",
                    "no_gateway_observation",
                    now_ms,
                    events,
                )?;
                transitions += 1;
            }
            continue;
        };
        if silence > timeout_ms.saturating_mul(NODE_OFFLINE_AFTER_TIMEOUTS) {
            release_node_leases(tx, &node_id, "gateway_timeout", false, now_ms, events)?;
            set_node_status(
                tx,
                &node_id,
                NodeStatus::Offline,
                "runtime",
                "gateway_timeout_no_channel",
                now_ms,
                events,
            )?;
            transitions += 1;
        } else if silence > timeout_ms && status != NodeStatus::Stale.as_str() {
            release_node_leases(tx, &node_id, "gateway_timeout", false, now_ms, events)?;
            set_node_status(
                tx,
                &node_id,
                NodeStatus::Stale,
                "runtime",
                "gateway_timeout",
                now_ms,
                events,
            )?;
            transitions += 1;
        }
    }
    transitions += reconcile_reservations(tx, now_ms, events)?;
    Ok(transitions)
}

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

fn node_view(
    conn: &Connection,
    node: &NodeRow,
    now_ms: i64,
    with_bindings: bool,
) -> Result<Value, RpcError> {
    let held = held_usage(conn, &node.node_id)?;
    let spent = node_spent_cny(conn, &node.node_id)?;
    let mut view = json!({
        "nodeId": node.node_id,
        "identity": node.identity,
        "displayName": node.display_name,
        "status": node.status,
        "authority": "runtime",
        "capabilities": node.capabilities,
        "allowedDirs": node.allowed_dirs,
        "allowedTools": node.allowed_tools,
        "sandboxEnforced": node.sandbox_enforced,
        "os": node.os,
        "arch": node.arch,
        "runtimeVersion": node.runtime_version,
        "protocolVersion": node.protocol_version,
        "generation": node.gateway_generation,
        "sessionBound": node.gateway_session_id.is_some(),
        "lastSeenMs": node.last_seen_ms,
        "lastNodePingMs": node.last_node_ping_ms,
        "gatewaySilenceMs": node.silence_ms(now_ms),
        "timeoutMs": node.timeout_ms,
        "leaseTtlMs": node.lease_ttl_ms,
        "capacity": {
            "maxConcurrency": node.max_concurrency,
            "cpuCores": node.cpu_cores,
            "memoryMb": node.memory_mb,
            "gpuCount": node.gpu_count,
            "heldClaims": held.claims,
            "heldCpu": held.cpu,
            "heldMemoryMb": held.memory_mb,
            "heldGpu": held.gpu,
            "freeSlots": (node.max_concurrency - held.claims).max(0),
            "freeCpu": (node.cpu_cores - held.cpu).max(0),
        },
        "budget": {
            "maxReservedCny": round_cny(node.max_reserved_cny),
            "maxLeaseCny": round_cny(node.max_lease_cny),
            "reservedCny": round_cny(held.reserved_cny),
            "spentCny": round_cny(spent),
            "headroomCny": round_cny((node.max_reserved_cny - spent - held.reserved_cny).max(0.0)),
        },
        "claimable": node.status().accepts_claims()
            && node.max_concurrency > held.claims
            && node.cpu_cores > held.cpu
            && node.max_reserved_cny - spent - held.reserved_cny > 1e-9,
    });
    if with_bindings {
        let members: Vec<Value> = {
            let mut stmt = conn
                .prepare(
                    "SELECT m.id,m.swarm_id,m.role,m.status,s.goal FROM swarm_members m \
                     JOIN swarms s ON s.id=m.swarm_id WHERE m.node_id=?1 \
                     ORDER BY m.created_at_ms ASC, m.id ASC LIMIT 200",
                )
                .map_err(internal)?;
            let rows = stmt
                .query_map(params![node.node_id], |r| {
                    Ok(json!({
                        "memberId": r.get::<_, String>(0)?,
                        "swarmId": r.get::<_, String>(1)?,
                        "role": r.get::<_, String>(2)?,
                        "status": r.get::<_, String>(3)?,
                        "swarmGoal": r.get::<_, String>(4)?,
                    }))
                })
                .map_err(internal)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(internal)?;
            rows
        };
        view["members"] = json!(members);
        view["leases"] = json!(lease_rows(conn, &node.node_id)?);
    }
    Ok(view)
}

fn lease_rows(conn: &Connection, node_id: &str) -> Result<Vec<Value>, RpcError> {
    let mut stmt = conn
        .prepare(
            "SELECT r.reservation_id,r.lease_id,r.task_id,r.swarm_id,r.member_id,r.amount_cny,\
             r.cpu,r.memory_mb,r.gpu,r.gateway_generation,l.fencing_token,l.expires_at_ms,l.status \
             FROM remote_reservations r JOIN task_leases l ON l.lease_id=r.lease_id \
             WHERE r.node_id=?1 AND r.state='held' ORDER BY r.created_at_ms ASC, r.reservation_id",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![node_id], |r| {
            Ok(json!({
                "reservationId": r.get::<_, String>(0)?,
                "leaseId": r.get::<_, String>(1)?,
                "taskId": r.get::<_, String>(2)?,
                "swarmId": r.get::<_, String>(3)?,
                "memberId": r.get::<_, String>(4)?,
                "reservedCny": round_cny(r.get::<_, f64>(5)?),
                "cpu": r.get::<_, i64>(6)?,
                "memoryMb": r.get::<_, i64>(7)?,
                "gpu": r.get::<_, i64>(8)?,
                "generation": r.get::<_, i64>(9)?,
                "fencingToken": r.get::<_, i64>(10)?,
                "expiresAtMs": r.get::<_, i64>(11)?,
                "leaseStatus": r.get::<_, String>(12)?,
            }))
        })
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    Ok(rows)
}

fn list_nodes(conn: &Connection, params: &Value, now_ms: i64) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = opt_str(object, "swarmId");
    let sql = match swarm_id {
        Some(_) => format!(
            "SELECT {NODE_COLUMNS} FROM remote_nodes WHERE node_id IN \
             (SELECT DISTINCT node_id FROM swarm_members WHERE swarm_id=?1) ORDER BY registered_at_ms ASC, node_id"
        ),
        None => format!("SELECT {NODE_COLUMNS} FROM remote_nodes ORDER BY registered_at_ms ASC, node_id"),
    };
    let mut stmt = conn.prepare(&sql).map_err(internal)?;
    let mapped = |r: &rusqlite::Row<'_>| row_to_node(r);
    let nodes: Vec<NodeRow> = match swarm_id {
        Some(swarm_id) => stmt
            .query_map(params![swarm_id], mapped)
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?,
        None => stmt
            .query_map([], mapped)
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?,
    };
    let mut views = Vec::with_capacity(nodes.len());
    for node in &nodes {
        views.push(node_view(conn, node, now_ms, false)?);
    }
    Ok(json!({ "nodes": views, "count": views.len(), "authority": "runtime" }))
}

fn get_node(conn: &Connection, params: &Value, now_ms: i64) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let node_id = req_str(object, "nodeId")?;
    let node = conn
        .node_by_id(node_id)?
        .ok_or_else(|| not_found("node not found"))?;
    let admission = AdmissionRow::load(conn, &node.identity)?;
    let mut view = node_view(conn, &node, now_ms, true)?;
    view["admission"] = match admission {
        Some(a) => json!({
            "identity": a.identity,
            "active": a.active(),
            "capabilities": a.capabilities,
            "maxConcurrency": a.max_concurrency,
            "cpuCores": a.cpu_cores,
            "memoryMb": a.memory_mb,
            "gpuCount": a.gpu_count,
            "maxReservedCny": round_cny(a.max_reserved_cny),
            "maxLeaseCny": round_cny(a.max_lease_cny),
            "requireConfined": a.require_confined,
            "revokedAtMs": a.revoked_at_ms,
        }),
        None => Value::Null,
    };
    Ok(view)
}

fn node_capacity(conn: &Connection, params: &Value, now_ms: i64) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let node_id = req_str(object, "nodeId")?;
    let node = conn
        .node_by_id(node_id)?
        .ok_or_else(|| not_found("node not found"))?;
    let held = held_usage(conn, &node.node_id)?;
    let spent = node_spent_cny(conn, &node.node_id)?;
    Ok(json!({
        "nodeId": node.node_id,
        "status": node.status,
        "atMs": now_ms,
        "declared": {
            "maxConcurrency": node.max_concurrency,
            "cpuCores": node.cpu_cores,
            "memoryMb": node.memory_mb,
            "gpuCount": node.gpu_count,
        },
        "held": {
            "claims": held.claims,
            "cpu": held.cpu,
            "memoryMb": held.memory_mb,
            "gpu": held.gpu,
            "reservedCny": round_cny(held.reserved_cny),
        },
        "free": {
            "slots": (node.max_concurrency - held.claims).max(0),
            "cpu": (node.cpu_cores - held.cpu).max(0),
            "memoryMb": (node.memory_mb - held.memory_mb).max(0),
            "gpu": (node.gpu_count - held.gpu).max(0),
            "budgetCny": round_cny((node.max_reserved_cny - spent - held.reserved_cny).max(0.0)),
        },
        "budget": {
            "capCny": round_cny(node.max_reserved_cny),
            "perClaimCny": round_cny(node.max_lease_cny),
            "spentCny": round_cny(spent),
            "reservedCny": round_cny(held.reserved_cny),
        },
    }))
}

fn node_assignments(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let node_id = req_str(object, "nodeId")?;
    let node = conn
        .node_by_id(node_id)?
        .ok_or_else(|| not_found("node not found"))?;
    let leases = lease_rows(conn, &node.node_id)?;
    Ok(json!({
        "nodeId": node.node_id,
        "status": node.status,
        "generation": node.gateway_generation,
        "leases": leases,
        "count": leases.len(),
    }))
}

fn admission_list(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let include_revoked = match object.get("includeRevoked") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(v)) => *v,
        Some(_) => return Err(invalid("includeRevoked must be a boolean")),
    };
    let sql = format!(
        "SELECT identity,display_name,capabilities_json,max_concurrency,cpu_cores,memory_mb,\
         gpu_count,max_reserved_cny,max_lease_cny,require_confined,added_by,created_at_ms,\
         revoked_at_ms FROM remote_node_admissions {} ORDER BY created_at_ms ASC, identity",
        if include_revoked {
            ""
        } else {
            "WHERE revoked_at_ms IS NULL"
        }
    );
    let mut stmt = conn.prepare(&sql).map_err(internal)?;
    let rows = stmt
        .query_map([], |r| {
            Ok(json!({
                "identity": r.get::<_, String>(0)?,
                "displayName": r.get::<_, String>(1)?,
                "capabilities": parse_list(&r.get::<_, String>(2)?),
                "maxConcurrency": r.get::<_, i64>(3)?,
                "cpuCores": r.get::<_, i64>(4)?,
                "memoryMb": r.get::<_, i64>(5)?,
                "gpuCount": r.get::<_, i64>(6)?,
                "maxReservedCny": round_cny(r.get::<_, f64>(7)?),
                "maxLeaseCny": round_cny(r.get::<_, f64>(8)?),
                "requireConfined": r.get::<_, i64>(9)? != 0,
                "addedBy": r.get::<_, String>(10)?,
                "createdAtMs": r.get::<_, i64>(11)?,
                "revokedAtMs": r.get::<_, Option<i64>>(12)?,
            }))
        })
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    Ok(json!({ "admissions": rows, "count": rows.len() }))
}

// ---------------------------------------------------------------------------
// RPC entry points (wired into the Engine like collab / delivery / memory)
// ---------------------------------------------------------------------------

/// Executes one mutating remote method inside the Engine transaction.
///
/// Same argument shape as `collab::handle`, so the Engine routes it the same way.
/// The six `remote.*` methods are the node-facing surface: they read the trusted
/// `nodeId` + `sessionId` the gateway injected ([`channel_evidence`]) and nothing
/// else. The `node.*` methods are coordinator-side (operator RPC, dashboard, or an
/// in-process adapter) and take explicit [`GatewayEvidence`] under
/// [`EVIDENCE_KEY`] where a gateway observation is being reported.
pub fn handle(
    tx: &Transaction<'_>,
    root: &crate::paths::SwarmRoot,
    method: &str,
    params: &Value,
    now_ms: i64,
    policy: &crate::config::RiskPolicy,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    handle_inner(tx, Some(root), method, params, now_ms, Some(policy))
}

/// Full surface, including the completion protocol.
pub fn handle_scoped(
    tx: &Transaction<'_>,
    root: &crate::paths::SwarmRoot,
    method: &str,
    params: &Value,
    now_ms: i64,
    policy: &crate::config::RiskPolicy,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    handle(tx, root, method, params, now_ms, policy)
}

fn handle_inner(
    tx: &Transaction<'_>,
    root: Option<&crate::paths::SwarmRoot>,
    method: &str,
    params: &Value,
    now_ms: i64,
    policy: Option<&crate::config::RiskPolicy>,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    if !has_remote_schema(tx) {
        return Err(conflict(
            "the remote node schema is not installed; this runtime predates Phase 3 (schema 17)",
        ));
    }
    // Node-facing surface (the transport allowlist).
    match method {
        "remote.connect" => return connect_node(tx, params, now_ms),
        "remote.heartbeat" => {
            let evidence = channel_evidence(tx, params, now_ms)?;
            return heartbeat_node(tx, &evidence, params, now_ms);
        }
        "remote.claim" => {
            let evidence = channel_evidence(tx, params, now_ms)?;
            let root = root.ok_or_else(|| conflict("claim requires Runtime storage"))?;
            let (mut result, events) = claim_task(tx, &evidence, params, now_ms)?;
            if result["claimed"] == true {
                let task = &result["task"];
                let response = crate::collab::query(tx, root, "worker.assignment", task)?;
                let a = &response["assignment"];
                if a["leaseId"] != result["leaseId"]
                    || a["workspaceKind"] != "general"
                    || a["taskId"] != task["taskId"]
                {
                    return Err(conflict("claim assignment no longer matches its lease"));
                }
                let store = crate::objects::ObjectStore::new(root);
                let mut inputs = Vec::new();
                for report in a["dependencyReports"]
                    .as_array()
                    .ok_or_else(|| conflict("missing dependency manifest"))?
                {
                    if report["verified"] != true {
                        return Err(conflict("unverified prerequisite report"));
                    }
                    let digest = report["digest"]
                        .as_str()
                        .ok_or_else(|| conflict("missing dependency digest"))?;
                    let bytes = store
                        .read_verified(digest)
                        .map_err(|_| conflict("cannot verify prerequisite report"))?;
                    let text = String::from_utf8(bytes)
                        .map_err(|_| conflict("prerequisite is not UTF-8"))?;
                    inputs.push(
                        json!({"taskId":report["taskId"], "digest":digest, "reportText":text}),
                    );
                }
                let assignment = json!({
                    "swarmId":task["swarmId"], "memberId":task["memberId"], "taskId":task["taskId"],
                    "title":a["title"], "description":a["description"], "attempt":a["attempt"],
                    "workspaceKind":"general", "leaseId":a["leaseId"], "fencingToken":a["fencingToken"],
                    "inputs":inputs,
                });
                // No directory grants, local paths or operator RPCs on the wire.
                result = json!({"claimed":true, "assignment":assignment, "leaseId":a["leaseId"],
                    "fencingToken":a["fencingToken"], "attempt":a["attempt"], "expiresAtMs":a["expiresAtMs"],
                    "reservedCny":result["reservedCny"], "reservationId":result["reservationId"],
                    "task":{"taskId":task["taskId"],"memberId":task["memberId"],"swarmId":task["swarmId"],"workspaceKind":"general"}});
                if serde_json::to_vec(&result).map_err(internal)?.len() > 900 * 1024 {
                    return Err(conflict("verified inputs exceed the remote response limit"));
                }
            } else {
                result["assignment"] = Value::Null;
            }
            return Ok((result, events));
        }
        "remote.finish" => {
            let (Some(root), Some(policy)) = (root, policy) else {
                return Err(conflict(
                    "remote.finish needs the collab-shaped entry point remote::handle (root + risk policy)",
                ));
            };
            let evidence = channel_evidence(tx, params, now_ms)?;
            return finish_claim(tx, root, policy, &evidence, params, now_ms);
        }
        "remote.fail" => {
            let (Some(root), Some(policy)) = (root, policy) else {
                return Err(conflict(
                    "remote.fail needs the collab-shaped entry point remote::handle (root + risk policy)",
                ));
            };
            let evidence = channel_evidence(tx, params, now_ms)?;
            return fail_claim(tx, root, policy, &evidence, params, now_ms);
        }
        "remote.disconnect" => {
            let evidence = channel_evidence(tx, params, now_ms)?;
            return disconnect_node(tx, Some(&evidence), params, now_ms);
        }
        _ => {}
    }
    // Coordinator-side surface.
    match method {
        "node.admit" => admit_node(tx, params, now_ms),
        "node.admissionRevoke" => revoke_admission(tx, params, now_ms),
        "node.drain" => drain_node(tx, params, now_ms),
        "node.resume" => resume_node(tx, params, now_ms),
        "node.suspend" => suspend_node(tx, params, now_ms),
        "node.revoke" => revoke_node(tx, params, now_ms),
        "node.unregister" => unregister_node(tx, params, now_ms),
        "node.register" => register_node(tx, &take_evidence(params)?, params, now_ms),
        "node.report" => report_gateway(tx, &take_evidence(params)?, params, now_ms),
        "node.heartbeat" => heartbeat_node(tx, &take_evidence(params)?, params, now_ms),
        "node.claim" => claim_task(tx, &take_evidence(params)?, params, now_ms),
        "node.renew" => renew_claim(tx, &take_evidence(params)?, params, now_ms),
        "node.release" => release_claim(tx, &take_evidence(params)?, params, now_ms),
        "node.disconnect" => {
            let evidence = params
                .as_object()
                .and_then(|m| m.get(EVIDENCE_KEY))
                .map(|value| GatewayEvidence::from_value(Some(value)))
                .transpose()?;
            disconnect_node(tx, evidence.as_ref(), params, now_ms)
        }
        _ => Err(not_found(format!("method not found: {method}"))),
    }
}

/// Executes one read-only remote method.
pub fn query(conn: &Connection, method: &str, params: &Value) -> Result<Value, RpcError> {
    let now_ms = crate::util::now_ms();
    if !has_remote_schema(conn) {
        return Ok(json!({
            "nodes": [], "count": 0, "available": false,
            "reason": "the remote node schema (version 17) is not installed",
        }));
    }
    match method {
        "node.list" => list_nodes(conn, params, now_ms),
        "node.get" => get_node(conn, params, now_ms),
        "node.capacity" => node_capacity(conn, params, now_ms),
        "node.assignments" => node_assignments(conn, params),
        "node.admissionList" => admission_list(conn, params),
        _ => Err(not_found(format!("method not found: {method}"))),
    }
}

/// Anything that can run one Runtime method. `Client` (local IPC) and the
/// Engine's in-process call path both satisfy it, so an integration only has to
/// supply transport.
pub trait RpcChannel {
    fn call(&self, method: &str, params: Value) -> Result<Value, RpcError>;
}

impl RpcChannel for crate::client::Client {
    fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.request(method, params)
    }
}

/// Typed facade over [`RpcChannel`] implementing the Phase 3 call contract, so an
/// integration only has to supply transport. Two paths, deliberately separate:
///
/// * [`RemoteNodes::forward`] (and `connect`/`heartbeat`/`claim`/`finish`/`fail`/
///   `disconnect_node`) is what the SSH gateway calls on behalf of a node. It mirrors
///   `remote_transport::sanitize_params`: screen the peer's message with
///   [`validate_node_request`], strip every authority field with
///   [`sanitize_node_params`], then inject the trusted `nodeId` and the pinned
///   `sessionId`. A node-facing request therefore cannot smuggle authority even by
///   accident.
/// * The `node_*` helpers are the coordinator-side aliases (`node.admit`,
///   `node.report`, `node.claim`, …) reachable over the trusted local IPC or an
///   in-process call; they pass params through untouched.
pub struct RemoteNodes<C: RpcChannel> {
    channel: C,
}

impl<C: RpcChannel> RemoteNodes<C> {
    pub fn new(channel: C) -> Self {
        Self { channel }
    }

    pub fn channel(&self) -> &C {
        &self.channel
    }

    fn send(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.channel.call(method, params)
    }

    /// Operator: allowlist a gateway identity and its ceilings.
    pub fn admit(&self, params: Value) -> Result<Value, RpcError> {
        self.send("node.admit", params)
    }

    /// Operator: revoke an identity's admission.
    pub fn revoke_admission(&self, params: Value) -> Result<Value, RpcError> {
        self.send("node.admissionRevoke", params)
    }

    /// Operator views.
    pub fn list(&self, params: Value) -> Result<Value, RpcError> {
        self.send("node.list", params)
    }

    pub fn get(&self, node_id: &str) -> Result<Value, RpcError> {
        self.send("node.get", json!({ "nodeId": node_id }))
    }

    pub fn capacity(&self, node_id: &str) -> Result<Value, RpcError> {
        self.send("node.capacity", json!({ "nodeId": node_id }))
    }

    pub fn assignments(&self, node_id: &str) -> Result<Value, RpcError> {
        self.send("node.assignments", json!({ "nodeId": node_id }))
    }

    /// Operator lifecycle control.
    pub fn drain(&self, node_id: &str, reason: &str) -> Result<Value, RpcError> {
        self.send("node.drain", json!({ "nodeId": node_id, "reason": reason }))
    }

    pub fn suspend(&self, node_id: &str, reason: &str) -> Result<Value, RpcError> {
        self.send(
            "node.suspend",
            json!({ "nodeId": node_id, "reason": reason }),
        )
    }

    pub fn resume(&self, node_id: &str) -> Result<Value, RpcError> {
        self.send("node.resume", json!({ "nodeId": node_id }))
    }

    pub fn revoke(&self, node_id: &str, reason: &str) -> Result<Value, RpcError> {
        self.send(
            "node.revoke",
            json!({ "nodeId": node_id, "reason": reason }),
        )
    }

    pub fn unregister(&self, node_id: &str) -> Result<Value, RpcError> {
        self.send("node.unregister", json!({ "nodeId": node_id }))
    }

    /// Adapter: a node described itself on an authenticated channel.
    pub fn register(
        &self,
        evidence: &GatewayEvidence,
        declaration: &Value,
    ) -> Result<Value, RpcError> {
        self.node_call("node.register", evidence, declaration)
    }

    /// Adapter: authoritative channel observation (`online`/`draining`/`offline`).
    pub fn report(
        &self,
        evidence: &GatewayEvidence,
        node_id: &str,
        state: &str,
        reason: &str,
    ) -> Result<Value, RpcError> {
        // A report is adapter-only, so it is not screened as node-facing: the
        // adapter is the caller and its evidence is attached directly.
        let prepared = attach_evidence(
            &json!({ "nodeId": node_id, "state": state, "reason": reason }),
            evidence,
        );
        self.send("node.report", prepared)
    }

    /// Adapter: the channel closed. `session_closed` also confirms the remote
    /// process tree is gone, which is what unblocks re-dispatch.
    pub fn disconnect(
        &self,
        evidence: Option<&GatewayEvidence>,
        node_id: &str,
        reason: &str,
        session_closed: bool,
    ) -> Result<Value, RpcError> {
        let base = json!({
            "nodeId": node_id,
            "reason": reason,
            "sessionClosed": session_closed,
        });
        let prepared = match evidence {
            Some(evidence) => attach_evidence(&base, evidence),
            None => base,
        };
        self.send("node.disconnect", prepared)
    }

    /// Node-initiated call, screened then evidence-stamped.
    pub fn node_call(
        &self,
        method: &str,
        evidence: &GatewayEvidence,
        params: &Value,
    ) -> Result<Value, RpcError> {
        validate_node_request(method, params)?;
        let prepared = attach_evidence(params, evidence);
        self.send(method, prepared)
    }

    /// Forwards one node-facing call exactly as the SSH gateway does: screen the
    /// peer's params ([`validate_node_request`] also rejects a peer-supplied
    /// `nodeId`/`sessionId`), strip every authority field, then inject the trusted
    /// channel identity and the pinned session capability.
    pub fn forward(
        &self,
        method: &str,
        node_id: &str,
        session_id: Option<&str>,
        params: &Value,
    ) -> Result<Value, RpcError> {
        validate_node_request(method, params)?;
        let mut prepared = match sanitize_node_params(params) {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        if method == "remote.connect" {
            if prepared.contains_key("sessionId") {
                return Err(forbidden("remote.connect must not carry a sessionId"));
            }
        } else {
            let session_id = session_id
                .ok_or_else(|| forbidden(format!("{method} needs a pinned sessionId")))?;
            prepared.insert("sessionId".to_string(), json!(session_id));
        }
        prepared.insert("nodeId".to_string(), json!(node_id));
        self.send(method, Value::Object(prepared))
    }

    /// `remote.connect` for a channel whose trusted node id is `node_id`.
    pub fn connect(&self, node_id: &str, declaration: &Value) -> Result<Value, RpcError> {
        self.forward("remote.connect", node_id, None, declaration)
    }

    pub fn heartbeat(
        &self,
        node_id: &str,
        session_id: &str,
        renew: bool,
    ) -> Result<Value, RpcError> {
        self.forward(
            "remote.heartbeat",
            node_id,
            Some(session_id),
            &json!({ "renew": renew }),
        )
    }

    pub fn claim(
        &self,
        node_id: &str,
        session_id: &str,
        swarm_id: &str,
        task_id: Option<&str>,
    ) -> Result<Value, RpcError> {
        let mut params = json!({ "swarmId": swarm_id });
        if let Some(task_id) = task_id {
            params["taskId"] = json!(task_id);
        }
        self.forward("remote.claim", node_id, Some(session_id), &params)
    }

    pub fn finish(
        &self,
        node_id: &str,
        session_id: &str,
        lease_id: &str,
        fencing_token: i64,
        deliverable: &Value,
    ) -> Result<Value, RpcError> {
        self.forward(
            "remote.finish",
            node_id,
            Some(session_id),
            &json!({
                "leaseId": lease_id,
                "fencingToken": fencing_token,
                "reportText": deliverable["reportText"],
            }),
        )
    }

    pub fn fail(
        &self,
        node_id: &str,
        session_id: &str,
        lease_id: &str,
        fencing_token: i64,
        reason: &str,
    ) -> Result<Value, RpcError> {
        self.forward(
            "remote.fail",
            node_id,
            Some(session_id),
            &json!({ "leaseId": lease_id, "fencingToken": fencing_token, "reason": reason }),
        )
    }

    pub fn node_disconnect(
        &self,
        node_id: &str,
        session_id: &str,
        reason: &str,
    ) -> Result<Value, RpcError> {
        self.forward(
            "remote.disconnect",
            node_id,
            Some(session_id),
            &json!({ "reason": reason }),
        )
    }

    pub fn node_heartbeat(
        &self,
        evidence: &GatewayEvidence,
        node_id: &str,
    ) -> Result<Value, RpcError> {
        self.node_call("node.heartbeat", evidence, &json!({ "nodeId": node_id }))
    }

    pub fn node_claim(
        &self,
        evidence: &GatewayEvidence,
        node_id: &str,
        swarm_id: &str,
        task_id: Option<&str>,
    ) -> Result<Value, RpcError> {
        let mut params = json!({ "nodeId": node_id, "swarmId": swarm_id });
        if let Some(task_id) = task_id {
            params["taskId"] = json!(task_id);
        }
        self.node_call("node.claim", evidence, &params)
    }

    pub fn renew(
        &self,
        evidence: &GatewayEvidence,
        node_id: &str,
        lease_id: &str,
        fencing_token: i64,
        ttl_ms: Option<i64>,
    ) -> Result<Value, RpcError> {
        let mut params =
            json!({ "nodeId": node_id, "leaseId": lease_id, "fencingToken": fencing_token });
        if let Some(ttl_ms) = ttl_ms {
            params["ttlMs"] = json!(ttl_ms);
        }
        self.node_call("node.renew", evidence, &params)
    }

    pub fn release(
        &self,
        evidence: &GatewayEvidence,
        node_id: &str,
        lease_id: &str,
        fencing_token: i64,
        reason: &str,
    ) -> Result<Value, RpcError> {
        self.node_call(
            "node.release",
            evidence,
            &json!({
                "nodeId": node_id,
                "leaseId": lease_id,
                "fencingToken": fencing_token,
                "reason": reason,
            }),
        )
    }
}

// ---------------------------------------------------------------------------
// Unit tests for the pure contract pieces (the behaviour suite lives in
// tests/support/remote.rs)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence() -> GatewayEvidence {
        GatewayEvidence {
            identity: "worker@dg-hk.nvpn#ssh-ed25519:AAAAKEY".to_string(),
            fingerprint: "SHA256:abc".to_string(),
            session_id: "s-1".to_string(),
            generation: 1,
            observed_at_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn node_facing_surface_is_exactly_the_transport_allowlist() {
        // The SSH gateway forwards a fixed method list; this handler surface must
        // not drift from it in either direction, or a node call dies at the
        // boundary. `remote_transport` is a binary module, so the parity check is
        // textual on its source.
        let source = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/remote_transport.rs"
        ))
        .expect("remote_transport.rs must exist for the allowlist parity check");
        let start = source
            .find("const ALLOWED_METHODS: &[&str] = &[")
            .expect("ALLOWED_METHODS in remote_transport.rs");
        let body = &source[start..];
        let body = &body[..body.find("];").expect("ALLOWED_METHODS terminator")];
        let mut forwarded: BTreeSet<String> = BTreeSet::new();
        let mut rest = body;
        while let Some(open) = rest.find('"') {
            rest = &rest[open + 1..];
            let Some(close) = rest.find('"') else { break };
            let value = &rest[..close];
            if value.starts_with("remote.") {
                forwarded.insert(value.to_string());
            }
            rest = &rest[close + 1..];
        }
        let local: BTreeSet<String> = NODE_FACING_METHODS.iter().map(|s| s.to_string()).collect();
        assert_eq!(
            forwarded, local,
            "remote_transport::ALLOWED_METHODS and remote::NODE_FACING_METHODS disagree"
        );
        for method in OPERATOR_METHODS {
            assert!(
                is_write_method(method),
                "{method} missing from WRITE_METHODS"
            );
            assert!(
                !is_node_facing_method(method),
                "{method} is coordinator-side and must not be node-facing"
            );
        }
        for method in READ_METHODS {
            assert!(is_read_method(method));
            assert!(
                !is_node_facing_method(method),
                "{method} exposes the registry"
            );
        }
        for method in NODE_FACING_METHODS {
            assert!(
                is_write_method(method),
                "{method} must be routed as a write"
            );
        }
        assert!(!is_node_facing_method("worker.writerEnd"));
        assert!(!is_node_facing_method("deliverable.add"));
        assert!(!is_node_facing_method("task.complete"));
        assert!(!is_node_facing_method("secret.register"));
        assert!(!is_node_facing_method("member.grant"));
        assert!(!is_node_facing_method("swarm.create"));
    }

    #[test]
    fn node_requests_carry_no_local_authority() {
        assert!(validate_node_request("remote.heartbeat", &json!({ "cpu": 2 })).is_ok());
        // Coordinator-side methods are unreachable from a node channel.
        for method in [
            "node.admit",
            "node.report",
            "node.disconnect",
            "node.revoke",
            "node.list",
            "node.get",
            "task.complete",
            "deliverable.add",
            "member.grant",
        ] {
            let error = validate_node_request(method, &json!({ "nodeId": "n-1" })).unwrap_err();
            assert_eq!(error.code, ErrorCode::Forbidden, "{method} must be blocked");
        }
        // Authority fields and local handles are rejected wherever they appear.
        for params in [
            json!({ "swarmId": "s-1", "identity": "someone@else" }),
            json!({ "swarmId": "s-1", "status": "online" }),
            json!({ "swarmId": "s-1", "gatewayEvidence": { "identity": "x" } }),
            json!({ "swarmId": "s-1", "maxReservedCny": 1000 }),
            json!({ "swarmId": "s-1", "nested": { "token": "abc" } }),
            json!({ "swarmId": "s-1", "lease": [{ "authToken": "abc" }] }),
            json!({ "swarmId": "s-1", "sessionId": "forged" }),
            json!({ "swarmId": "s-1", "nodeId": "other-node" }),
        ] {
            let error = validate_node_request("remote.claim", &params).unwrap_err();
            assert_eq!(error.code, ErrorCode::Forbidden, "{params} must be blocked");
        }
        // Local paths / db URIs are refused in path-like fields.
        for text in [
            "/Users/lucas/.tango/swarm/db/swarm.db",
            "file:///tmp/x.db",
            "sqlite:/tmp/x.db",
            "../escape",
            "/srv/work",
            "C:\\Users\\x\\swarm.db",
        ] {
            assert!(
                looks_like_local_target(text),
                "{text} must look like a local target"
            );
            let error = validate_node_request(
                "remote.finish",
                &json!({ "leaseId": "l-1", "deliverable": { "refUri": text } }),
            )
            .unwrap_err();
            assert_eq!(error.code, ErrorCode::Forbidden, "{text} must be blocked");
        }
        // Content-addressed refs and opaque workspace labels stay allowed.
        assert!(validate_node_request(
            "remote.finish",
            &json!({ "leaseId": "l-1", "deliverable": { "refUri": "object://3f2a", "workspace": "task-ws" } })
        )
        .is_ok());
    }

    #[test]
    fn sanitize_strips_authority_fields_before_evidence_is_attached() {
        let spoofed = json!({
            "nodeId": "n-1",
            "status": "online",
            "identity": "attacker@host",
            "gatewayEvidence": { "identity": "attacker@host", "generation": 99 },
            "maxReservedCny": 99_999.0,
            "capabilities": ["code"],
            "deep": { "token": "t", "keep": 1 },
        });
        let clean = sanitize_node_params(&spoofed);
        let map = clean.as_object().unwrap();
        assert!(!map.contains_key("status"));
        assert!(!map.contains_key("identity"));
        assert!(!map.contains_key("gatewayEvidence"));
        assert!(!map.contains_key("maxReservedCny"));
        assert!(!map["deep"].as_object().unwrap().contains_key("token"));
        assert_eq!(map["deep"]["keep"], json!(1));
        assert_eq!(map["capabilities"], json!(["code"]));

        let prepared = attach_evidence(&spoofed, &evidence());
        let attached =
            GatewayEvidence::from_value(prepared.as_object().unwrap().get(EVIDENCE_KEY)).unwrap();
        assert_eq!(attached.identity, evidence().identity);
        assert_eq!(attached.generation, 1);
        assert_eq!(attached.session_id, "s-1");
    }

    #[test]
    fn evidence_parsing_is_strict() {
        assert!(GatewayEvidence::from_value(None).is_err());
        assert!(GatewayEvidence::from_value(Some(&json!({}))).is_err());
        let bad = json!({
            "identity": "two words", "sessionId": "s", "generation": 1
        });
        assert!(GatewayEvidence::from_value(Some(&bad)).is_err());
        let no_session = json!({ "identity": "a@b", "generation": 1 });
        assert!(GatewayEvidence::from_value(Some(&no_session)).is_err());
        let zero_gen = json!({ "identity": "a@b", "sessionId": "s", "generation": 0 });
        assert!(GatewayEvidence::from_value(Some(&zero_gen)).is_err());
    }

    #[test]
    fn only_gateway_states_are_assertable_and_only_online_accepts_claims() {
        for raw in ["online", "draining", "offline"] {
            assert!(NodeStatus::gateway_assertable(raw).is_some(), "{raw}");
        }
        for raw in ["stale", "suspended", "revoked", "registered", "junk"] {
            assert!(NodeStatus::gateway_assertable(raw).is_none(), "{raw}");
        }
        assert!(NodeStatus::Online.accepts_claims());
        for status in [
            NodeStatus::Registered,
            NodeStatus::Draining,
            NodeStatus::Stale,
            NodeStatus::Offline,
            NodeStatus::Suspended,
            NodeStatus::Revoked,
        ] {
            assert!(!status.accepts_claims(), "{:?}", status);
        }
        for status in [
            NodeStatus::Registered,
            NodeStatus::Online,
            NodeStatus::Draining,
            NodeStatus::Stale,
            NodeStatus::Offline,
            NodeStatus::Suspended,
            NodeStatus::Revoked,
        ] {
            assert_eq!(NodeStatus::parse(status.as_str()), Some(status));
        }
    }

    #[test]
    fn grant_matching_mirrors_the_local_scheduler_rules() {
        let dirs: Vec<String> = vec!["/srv/repo".to_string()];
        assert!(dir_allowed(&dirs, "/srv/repo"));
        assert!(dir_allowed(&dirs, "/srv/repo/sub"));
        assert!(dir_allowed(&dirs, "/srv/repo/"));
        assert!(!dir_allowed(&dirs, "/srv/other"));
        assert!(
            !dir_allowed(&dirs, "/srv/repoX"),
            "a sibling path sharing a prefix is not inside the grant"
        );
        assert!(
            !dir_allowed(&["/data/*".to_string()], "/data/x"),
            "collab's rule is exact-or-subtree: only a bare '*' is a wildcard"
        );
        assert!(dir_allowed(&["*".to_string()], "/anything"));
        let caps = vec!["code".to_string(), "*".to_string()];
        assert!(cap_granted(&caps, "review"));
        assert_eq!(
            missing_caps(
                &["code".to_string()],
                &["code".to_string(), "review".to_string()]
            ),
            vec!["review".to_string()]
        );
        assert!(tool_granted(
            &["bash".to_string(), "*".to_string()],
            "anything"
        ));
        assert!(!tool_granted(&["bash".to_string()], "write"));
    }

    #[test]
    fn ceilings_clamp_instead_of_widening() {
        let ceiling = vec!["code".to_string(), "research".to_string()];
        assert_eq!(
            within_ceiling(&ceiling, &["code".to_string(), "deploy".to_string()]),
            vec!["deploy".to_string()]
        );
        assert_eq!(
            within_ceiling(&ceiling, &["*".to_string()]),
            vec!["*".to_string()],
            "a node may never declare a wildcard over a finite ceiling"
        );
        assert!(within_ceiling(&["*".to_string()], &["anything".to_string()]).is_empty());
        assert_eq!(
            intersect_ceiling(&ceiling, &["code".to_string(), "deploy".to_string()]),
            vec!["code".to_string()]
        );
        assert_eq!(
            intersect_ceiling(&["*".to_string()], &["code".to_string()]),
            vec!["code".to_string()]
        );
    }
}
