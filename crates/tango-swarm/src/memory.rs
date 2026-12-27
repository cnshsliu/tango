//! Five-layer evidence memory (design 2026-12-23 §7, lines 73–105).
//!
//! Layers: `agent` (private), `task`, `swarm` (shared), `project` (long-term,
//! isolated per project) and `global` (de-identified experience). Shared
//! knowledge is structured and provenance-aware: every entry carries source,
//! evidence, confidence, status, scope, version, dependencies and
//! expiry/revalidation metadata.
//!
//! The lifecycle is:
//!
//!   discover -> hypothesis -> verify -> confirm -> promote -> revalidate
//!                       |                                  |
//!                       +-> reject                         +-> update / expire
//!
//! Promotion is evidence-driven and automatic in the sense that the Runtime
//! enforces the rules; it is initiated only by trusted operator RPC (`memory.*`
//! methods) and cannot be triggered by agents directly. Unverified conclusions
//! remain hypotheses. Code, tests, documents or independent verification can
//! promote knowledge. Project memory is isolated by project and can be
//! corrected, revoked and revalidated. Global experience requires
//! de-identification and policy checks and must not leak project-sensitive
//! data.
//!
//! The single entry point is `handle`, wired by the engine. `memory.*` methods
//! are trusted-operator only. As a defense-in-depth guard, an envelope shaped
//! like `agent.call` (`memberSessionToken` or top-level `action`) is rejected
//! with `FORBIDDEN`.
//!
//! Two invariants hold the layers together. First, verified standing belongs to a specific
//! wording: an edit that changes the title or body returns the entry to an unverified status
//! and leaves the old evidence on the superseded version, so a corrected claim must bring
//! fresh, CAS-backed evidence before it can verify, confirm or promote again. Second,
//! invalidation is transitive: rejecting, revoking, expiring, deleting or re-wording an entry
//! marks everything built on it - declared dependents and the copies promoted into broader
//! layers - as `stale`, and `memory.revalidate` restores a row only while its own proof and
//! everything it stands on are still intact.
//!
//! The method-by-method contract lives in `docs/swarm-memory.md`.

use std::collections::HashSet;

use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::{json, Map, Value};

use crate::events::NewEvent;
use crate::objects::{is_valid_digest, sha256_hex, ObjectStore};
use crate::paths::SwarmRoot;
use crate::protocol::{ErrorCode, RpcError};
use crate::util::uuid_v4;

#[cfg(test)]
const MIGRATION_SQL: &str = include_str!("../migrations/016_memory.sql");

const MAX_TITLE_LEN: usize = 200;
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_KEY_LEN: usize = 128;
const MAX_TAG_LEN: usize = 64;
const MAX_TAGS: usize = 16;
const MAX_AUDIENCE_IDS: usize = 32;
const MAX_ID_LEN: usize = 128;
const MAX_REASON_LEN: usize = 1000;
const MAX_SWEEP_EVENTS: usize = 200;
const MAX_CASCADE_STALE: usize = 200;

const LIVE_STATUSES: &[&str] = &["discovered", "hypothesis", "verified", "confirmed", "promoted"];
const TERMINAL_STATUSES: &[&str] = &["rejected", "expired", "revoked", "superseded"];

const SUFFICIENT_EVIDENCE_KINDS: &[&str] = &[
    "deliverable",
    "object",
    "test",
    "code",
    "document",
    "review",
    "experiment",
    "user_confirmation",
];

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

fn deidentification_error(issues: &[String]) -> RpcError {
    RpcError::with_details(
        ErrorCode::Conflict,
        "global memory failed de-identification checks",
        json!({"issues": issues}),
    )
}

fn internal(err: impl std::fmt::Display) -> RpcError {
    RpcError::new(ErrorCode::Internal, format!("memory: {err}"))
}

fn obj(args: &Value) -> Result<&Map<String, Value>, RpcError> {
    args.as_object().ok_or_else(|| invalid("params must be an object"))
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
        Some(v) => v
            .as_i64()
            .ok_or_else(|| invalid(format!("{key} must be an integer"))),
    }
}

fn opt_f64(object: &Map<String, Value>, key: &str, default: f64) -> Result<f64, RpcError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => {
            let n = v.as_f64().ok_or_else(|| invalid(format!("{key} must be a number")))?;
            if n.is_finite() && (0.0..=1.0).contains(&n) {
                Ok(n)
            } else {
                Err(invalid(format!("{key} must be between 0 and 1")))
            }
        }
    }
}

fn string_list(value: Option<&Value>, key: &str, max: usize) -> Result<Vec<String>, RpcError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            if items.len() > max {
                return Err(invalid(format!("{key} may contain at most {max} items")));
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let s = item
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid(format!("{key} must contain non-empty strings")))?;
                out.push(s.to_string());
            }
            Ok(out)
        }
        Some(_) => Err(invalid(format!("{key} must be an array of strings"))),
    }
}

fn is_valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_KEY_LEN
        && key
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b':'))
}

fn is_valid_layer(layer: &str) -> bool {
    matches!(layer, "agent" | "task" | "swarm" | "project" | "global")
}

fn scope_key(
    layer: &str,
    swarm_id: Option<&str>,
    member_id: Option<&str>,
    task_id: Option<&str>,
    project_digest: Option<&str>,
) -> String {
    match layer {
        "agent" => format!(
            "agent:{}:{}",
            swarm_id.unwrap_or(""),
            member_id.unwrap_or("")
        ),
        "task" => format!("task:{}:{}", swarm_id.unwrap_or(""), task_id.unwrap_or("")),
        "swarm" => format!("swarm:{}", swarm_id.unwrap_or("")),
        "project" => format!("project:{}", project_digest.unwrap_or("")),
        "global" => "global".into(),
        _ => "unknown".into(),
    }
}

fn project_digest_from_path(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    sha256_hex(trimmed.as_bytes())
}

fn swarm_project_digest(tx: &Transaction<'_>, swarm_id: &str) -> Result<Option<String>, RpcError> {
    let root: Option<Option<String>> = tx
        .query_row(
            "SELECT project_root FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(internal)?;
    Ok(root
        .flatten()
        .filter(|r: &String| !r.is_empty())
        .map(|r| project_digest_from_path(&r)))
}

fn valid_64_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn status_is_live(status: &str) -> bool {
    LIVE_STATUSES.contains(&status)
}

fn status_is_terminal(status: &str) -> bool {
    TERMINAL_STATUSES.contains(&status)
}

fn default_confidence(status: &str) -> f64 {
    match status {
        "discovered" => 0.3,
        "hypothesis" => 0.4,
        "verified" => 0.75,
        "confirmed" => 0.9,
        "promoted" => 0.8,
        _ => 0.3,
    }
}

/// Resolved scope of a memory entry.
struct Scope {
    layer: String,
    scope_key: String,
    swarm_id: Option<String>,
    member_id: Option<String>,
    task_id: Option<String>,
    project_digest: Option<String>,
}

impl Scope {
    fn from_params(
        tx: &Transaction<'_>,
        layer: &str,
        object: &Map<String, Value>,
    ) -> Result<Self, RpcError> {
        let swarm_id = opt_str(object, "swarmId").map(str::to_string);
        let member_id = opt_str(object, "memberId").map(str::to_string);
        let task_id = opt_str(object, "taskId").map(str::to_string);
        let mut project_digest = opt_str(object, "projectDigest").map(str::to_string);

        if layer == "agent" {
            let swarm = swarm_id.as_deref().ok_or_else(|| invalid("agent layer requires swarmId"))?;
            let member = member_id.as_deref().ok_or_else(|| invalid("agent layer requires memberId"))?;
            swarm_exists(tx, swarm)?;
            let ok: bool = tx
                .query_row(
                    "SELECT COUNT(*) FROM swarm_members WHERE id=?1 AND swarm_id=?2",
                    params![member, swarm],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(internal)?
                > 0;
            if !ok {
                return Err(not_found("member not found in this swarm"));
            }
        } else if layer == "task" {
            let swarm = swarm_id.as_deref().ok_or_else(|| invalid("task layer requires swarmId"))?;
            let task = task_id.as_deref().ok_or_else(|| invalid("task layer requires taskId"))?;
            swarm_exists(tx, swarm)?;
            let ok: bool = tx
                .query_row(
                    "SELECT COUNT(*) FROM tasks WHERE id=?1 AND swarm_id=?2",
                    params![task, swarm],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(internal)?
                > 0;
            if !ok {
                return Err(not_found("task not found in this swarm"));
            }
        } else if layer == "swarm" {
            let swarm = swarm_id.as_deref().ok_or_else(|| invalid("swarm layer requires swarmId"))?;
            swarm_exists(tx, swarm)?;
        } else if layer == "project" {
            if let Some(digest) = project_digest.as_deref() {
                if !valid_64_hex(digest) {
                    return Err(invalid("projectDigest must be 64 hex characters"));
                }
            } else if let Some(swarm) = swarm_id.as_deref() {
                swarm_exists(tx, swarm)?;
                let digest = swarm_project_digest(tx, swarm)?
                    .ok_or_else(|| invalid("swarm has no projectRoot; pass projectDigest"))?;
                project_digest = Some(digest);
            } else {
                return Err(invalid("project layer requires projectDigest or swarmId"));
            }
        } else if layer == "global"
            && (swarm_id.is_some()
                || member_id.is_some()
                || task_id.is_some()
                || project_digest.is_some())
        {
            return Err(invalid("global layer does not accept scope ids"));
        }

        let scope_key = scope_key(
            layer,
            swarm_id.as_deref(),
            member_id.as_deref(),
            task_id.as_deref(),
            project_digest.as_deref(),
        );
        // Only the columns the layer is allowed to carry survive. `project` promotions and
        // captures derive their digest from a `swarmId`, and storing that swarm id on the row
        // would violate the schema's scope CHECK (and blur which scope owns the entry).
        let (swarm_id, member_id, task_id, project_digest) = match layer {
            "agent" => (swarm_id, member_id, None, None),
            "task" => (swarm_id, None, task_id, None),
            "swarm" => (swarm_id, None, None, None),
            "project" => (None, None, None, project_digest),
            _ => (None, None, None, None),
        };
        Ok(Self {
            layer: layer.into(),
            scope_key,
            swarm_id,
            member_id,
            task_id,
            project_digest,
        })
    }
}

fn swarm_exists(tx: &Transaction<'_>, id: &str) -> Result<(), RpcError> {
    let n: i64 = tx
        .query_row("SELECT COUNT(*) FROM swarms WHERE id=?1", params![id], |r| {
            r.get(0)
        })
        .map_err(internal)?;
    if n == 0 {
        return Err(not_found(format!("swarm not found: {id}")));
    }
    Ok(())
}

/// Validates that an envelope is not trying to call memory methods through
/// `agent.call`. Agents have no direct memory access.
fn guard_agent_envelope(args: &Value) -> Result<(), RpcError> {
    if let Some(map) = args.as_object() {
        if map.contains_key("memberSessionToken") || map.contains_key("action") {
            return Err(forbidden("memory.* is trusted-operator RPC only; agents have no direct access"));
        }
    }
    Ok(())
}

pub fn is_memory_method(method: &str) -> bool {
    method.starts_with("memory.")
}

pub fn is_read_method(method: &str) -> bool {
    matches!(
        method,
        "memory.get" | "memory.list" | "memory.context" | "memory.history"
    )
}

pub fn is_write_method(method: &str) -> bool {
    matches!(
        method,
        "memory.capture"
            | "memory.verify"
            | "memory.confirm"
            | "memory.promote"
            | "memory.reject"
            | "memory.expire"
            | "memory.revalidate"
            | "memory.edit"
            | "memory.revoke"
            | "memory.delete"
            | "memory.depend"
    )
}

/// Executes one `memory.*` method inside the caller's transaction.
pub(crate) fn handle(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    method: &str,
    args: &Value,
    now: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    guard_agent_envelope(args)?;
    match method {
        "memory.capture" => capture(tx, root, args, now),
        "memory.get" => get(tx, args),
        "memory.list" => list(tx, args),
        "memory.context" => context(tx, args),
        "memory.history" => history(tx, args),
        "memory.verify" => verify_entry(tx, root, args, now),
        "memory.confirm" => confirm_entry(tx, root, args, now),
        "memory.promote" => promote_entry(tx, root, args, now),
        "memory.reject" => reject_entry(tx, args, now),
        "memory.expire" => expire_entry(tx, args, now),
        "memory.revalidate" => revalidate_entry(tx, root, args, now),
        "memory.edit" => edit_entry(tx, root, args, now),
        "memory.revoke" => revoke_entry(tx, args, now),
        "memory.delete" => delete_entry(tx, args, now),
        "memory.depend" => depend_entry(tx, args, now),
        _ => Err(not_found(format!("method not found: {method}"))),
    }
}

fn capture(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    args: &Value,
    now: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let layer = req_str(object, "layer")?;
    if !is_valid_layer(layer) {
        return Err(invalid(format!("unknown memory layer: {layer}")));
    }
    let scope = Scope::from_params(tx, layer, object)?;
    let key = req_str(object, "key")?;
    if !is_valid_key(key) {
        return Err(invalid("key must be 1-128 chars of [a-zA-Z0-9._:-]"));
    }
    let title = req_str(object, "title")?;
    if title.len() > MAX_TITLE_LEN {
        return Err(invalid("title too long"));
    }
    let body = req_str(object, "body")?;
    if body.is_empty() || body.len() > MAX_BODY_BYTES {
        return Err(invalid("body must be non-empty and at most 64 KiB"));
    }
    let body_digest = sha256_hex(body.as_bytes());
    let kind = opt_str(object, "kind").unwrap_or("fact");
    if !matches!(
        kind,
        "fact" | "conclusion" | "decision" | "interface_change" | "risk" | "failed_approach" | "preference"
    ) {
        return Err(invalid("unknown kind"));
    }
    let requested_status = opt_str(object, "status").unwrap_or("discovered");
    if !matches!(requested_status, "discovered" | "hypothesis") {
        return Err(invalid("capture status must be discovered or hypothesis"));
    }
    let status = requested_status.to_string();

    let confidence = opt_f64(object, "confidence", default_confidence(&status))?;
    let created_by = opt_str(object, "createdBy").unwrap_or("operator");
    let updated_by = created_by;
    if created_by.len() > MAX_ID_LEN {
        return Err(invalid("createdBy too long"));
    }
    let expires_at_ms = opt_i64(object, "expiresAtMs", 0)?;
    let expires = if expires_at_ms > 0 { Some(expires_at_ms) } else { None };
    let revalidate_after_ms = opt_i64(object, "revalidateAfterMs", 0)?;
    let revalidate = if revalidate_after_ms > 0 { Some(revalidate_after_ms) } else { None };

    let tags = string_list(object.get("tags"), "tags", MAX_TAGS)?;
    for tag in &tags {
        if tag.len() > MAX_TAG_LEN {
            return Err(invalid("tag too long"));
        }
    }
    let audience = string_list(object.get("audience"), "audience", MAX_AUDIENCE_IDS)?;
    let source_json = object.get("source").cloned().unwrap_or_else(|| json!({}));

    if layer == "global" {
        let deidentified = object
            .get("deidentified")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !deidentified {
            return Err(invalid("global layer requires deidentified acknowledgment"));
        }
        let issues = deidentification_issues(tx, root, title, body)?;
        if !issues.is_empty() {
            return Err(deidentification_error(&issues));
        }
    }

    // Idempotency: identical body for same scope/key returns the existing live entry.
    // A *different* body under the same key is a correction, not a new observation, and
    // must go through `memory.edit`: inserting a second live row for the same key would
    // leave an unverified capture beside the entry that earned `verified`, so readers
    // could no longer tell which claim the scope currently stands behind.
    if let Some(existing) = find_live_entry_by_key(tx, &scope.scope_key, key)? {
        if existing.body_digest == body_digest {
            return Ok((
                json!({
                    "memoryId": existing.id,
                    "layer": existing.layer,
                    "key": existing.key,
                    "version": existing.version,
                    "status": existing.status,
                    "deduplicated": true,
                }),
                Vec::new(),
            ));
        }
        return Err(conflict(format!(
            "key {key} is already live in this scope with different content ({}); use memory.edit to correct it",
            existing.id
        )));
    }

    let version = next_version(tx, &scope.scope_key, key);
    let id = format!("mem-{}", uuid_v4());
    tx.execute(
        "INSERT INTO memory_entries(
            id,layer,scope_key,key,version,kind,title,body,body_digest,status,confidence,
            swarm_id,member_id,task_id,project_digest,audience_json,tags_json,source_json,
            created_by,updated_by,created_at_ms,updated_at_ms,expires_at_ms,revalidate_after_ms
        ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?21,?22,?23)",
        params![
            id,
            scope.layer,
            scope.scope_key,
            key,
            version,
            kind,
            title,
            body,
            body_digest,
            status,
            confidence,
            scope.swarm_id,
            scope.member_id,
            scope.task_id,
            scope.project_digest,
            json!(audience).to_string(),
            json!(tags).to_string(),
            source_json.to_string(),
            created_by,
            updated_by,
            now,
            expires,
            revalidate,
        ],
    )
    .map_err(internal)?;

    let evidence = attach_evidence_from_params(tx, root, &id, object.get("evidence"), now)?;

    let mut events = Vec::new();
    let mut ev = NewEvent::new(
        "memory.captured",
        json!({
            "memoryId": &id,
            "layer": &scope.layer,
            "key": key,
            "version": version,
            "kind": kind,
            "status": &status,
            "confidence": confidence,
            "bodyDigest": &body_digest,
            "evidenceCount": evidence.len(),
        }),
    );
    ev.swarm_id = scope.swarm_id.clone();
    ev.task_id = scope.task_id.clone();
    events.push(ev);

    if let Some(deps) = object.get("dependencies") {
        add_dependencies(tx, &id, deps, now, &mut events)?;
    }

    Ok((
        json!({
            "memoryId": id,
            "layer": scope.layer,
            "key": key,
            "version": version,
            "status": status,
            "confidence": confidence,
            "evidenceCount": evidence.len(),
        }),
        events,
    ))
}

struct EntryRow {
    id: String,
    layer: String,
    scope_key: String,
    key: String,
    version: i64,
    kind: String,
    title: String,
    body: String,
    body_digest: String,
    status: String,
    prior_status: Option<String>,
    confidence: f64,
    swarm_id: Option<String>,
    member_id: Option<String>,
    task_id: Option<String>,
    project_digest: Option<String>,
    audience_json: String,
    tags_json: String,
    source_json: String,
    provenance_json: String,
    created_by: String,
    updated_by: String,
    created_at_ms: i64,
    updated_at_ms: i64,
    expires_at_ms: Option<i64>,
    revalidate_after_ms: Option<i64>,
    last_revalidated_at_ms: Option<i64>,
    revalidation_count: i64,
    superseded_by: Option<String>,
}

fn row_to_entry(r: &rusqlite::Row) -> Result<EntryRow, rusqlite::Error> {
    Ok(EntryRow {
        id: r.get(0)?,
        layer: r.get(1)?,
        scope_key: r.get(2)?,
        key: r.get(3)?,
        version: r.get(4)?,
        kind: r.get(5)?,
        title: r.get(6)?,
        body: r.get(7)?,
        body_digest: r.get(8)?,
        status: r.get(9)?,
        prior_status: r.get(10)?,
        confidence: r.get(11)?,
        swarm_id: r.get(12)?,
        member_id: r.get(13)?,
        task_id: r.get(14)?,
        project_digest: r.get(15)?,
        audience_json: r.get(16)?,
        tags_json: r.get(17)?,
        source_json: r.get(18)?,
        provenance_json: r.get(19)?,
        created_by: r.get(20)?,
        updated_by: r.get(21)?,
        created_at_ms: r.get(22)?,
        updated_at_ms: r.get(23)?,
        expires_at_ms: r.get(24)?,
        revalidate_after_ms: r.get(25)?,
        last_revalidated_at_ms: r.get(26)?,
        revalidation_count: r.get(27)?,
        superseded_by: r.get(28)?,
    })
}

fn find_entry_by_id(tx: &Transaction<'_>, id: &str) -> Result<EntryRow, RpcError> {
    tx.query_row(
        "SELECT id,layer,scope_key,key,version,kind,title,body,body_digest,status,prior_status,confidence,
                swarm_id,member_id,task_id,project_digest,audience_json,tags_json,source_json,provenance_json,
                created_by,updated_by,created_at_ms,updated_at_ms,expires_at_ms,revalidate_after_ms,
                last_revalidated_at_ms,revalidation_count,superseded_by
         FROM memory_entries WHERE id=?1",
        params![id],
        row_to_entry,
    )
    .map_err(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => not_found("memory entry not found"),
        other => internal(other),
    })
}

fn find_live_entry_by_key(
    tx: &Transaction<'_>,
    scope_key: &str,
    key: &str,
) -> Result<Option<EntryRow>, RpcError> {
    let row: Option<EntryRow> = tx
        .query_row(
            "SELECT id,layer,scope_key,key,version,kind,title,body,body_digest,status,prior_status,confidence,
                    swarm_id,member_id,task_id,project_digest,audience_json,tags_json,source_json,provenance_json,
                    created_by,updated_by,created_at_ms,updated_at_ms,expires_at_ms,revalidate_after_ms,
                    last_revalidated_at_ms,revalidation_count,superseded_by
             FROM memory_entries
             WHERE scope_key=?1 AND key=?2 AND status NOT IN ('superseded') AND superseded_by IS NULL
             ORDER BY version DESC LIMIT 1",
            params![scope_key, key],
            row_to_entry,
        )
        .optional()
        .map_err(internal)?;
    Ok(row.filter(|r| !status_is_terminal(&r.status)))
}

fn next_version(tx: &Transaction<'_>, scope_key: &str, key: &str) -> i64 {
    let current: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(version),0) FROM memory_entries WHERE scope_key=?1 AND key=?2",
            params![scope_key, key],
            |r| r.get(0),
        )
        .unwrap_or(0);
    current + 1
}

fn attach_evidence_from_params(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    entry_id: &str,
    evidence_value: Option<&Value>,
    now: i64,
) -> Result<Vec<String>, RpcError> {
    let items = match evidence_value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(arr)) => arr,
        Some(_) => return Err(invalid("evidence must be an array of objects")),
    };
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        ids.push(insert_evidence(tx, root, entry_id, item, now)?);
    }
    Ok(ids)
}

fn insert_evidence(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    entry_id: &str,
    item: &Value,
    now: i64,
) -> Result<String, RpcError> {
    let map = item
        .as_object()
        .ok_or_else(|| invalid("each evidence item must be an object"))?;
    let kind = req_str(map, "kind")?;
    if !matches!(
        kind,
        "deliverable" | "object" | "test" | "code" | "document" | "review" | "experiment" | "user_confirmation" | "event"
    ) {
        return Err(invalid("unknown evidence kind"));
    }
    let mut digest = opt_str(map, "digest").map(str::to_string);
    let deliverable_id = opt_str(map, "deliverableId").map(str::to_string);
    let event_seq: Option<i64> = map
        .get("eventSeq")
        .and_then(|v| v.as_i64())
        .filter(|n| *n > 0);
    let uri = opt_str(map, "uri");
    if let Some(u) = uri {
        if u.len() > 512 {
            return Err(invalid("evidence uri too long"));
        }
    }
    let note = opt_str(map, "note").unwrap_or("");
    if note.len() > 2000 {
        return Err(invalid("evidence note too long"));
    }
    let origin = opt_str(map, "origin").unwrap_or("");
    if origin.len() > MAX_ID_LEN {
        return Err(invalid("evidence origin too long"));
    }

    if let Some(del_id) = &deliverable_id {
        let row: Option<(Option<String>,)> = tx
            .query_row(
                "SELECT digest FROM deliverables WHERE id=?1",
                params![del_id],
                |r| Ok((r.get(0)?,)),
            )
            .optional()
            .map_err(internal)?;
        let del_digest = row.map(|r| r.0).unwrap_or(None);
        if let Some(expected) = &del_digest {
            if let Some(provided) = &digest {
                if provided != expected {
                    return Err(conflict("provided digest does not match deliverable digest"));
                }
            } else {
                digest = Some(expected.clone());
            }
        } else {
            return Err(not_found("deliverable not found"));
        }
    }

    if let Some(seq) = event_seq {
        let exists: bool = tx
            .query_row("SELECT COUNT(*) FROM events WHERE seq=?1", params![seq], |r| {
                r.get::<_, i64>(0)
            })
            .map_err(internal)?
            > 0;
        if !exists {
            return Err(not_found("event seq not found"));
        }
    }

    if let Some(d) = &digest {
        if !is_valid_digest(d) {
            return Err(invalid("digest must be 64 lowercase hex characters"));
        }
    }

    let verified = match &digest {
        Some(d) => i64::from(cas_digest_verified(tx, root, d)),
        None => 0,
    };

    let id = format!("mev-{}", uuid_v4());
    tx.execute(
        "INSERT INTO memory_evidence(id,entry_id,kind,digest,deliverable_id,event_seq,uri,note,origin,verified,created_at_ms) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![
            id,
            entry_id,
            kind,
            digest,
            deliverable_id,
            event_seq,
            uri,
            note,
            origin,
            verified,
            now,
        ],
    )
    .map_err(internal)?;
    Ok(id)
}

fn cas_digest_verified(tx: &Transaction<'_>, root: &SwarmRoot, digest: &str) -> bool {
    if !is_valid_digest(digest) {
        return false;
    }
    let registered: bool = match tx.query_row(
        "SELECT COUNT(*) FROM objects WHERE digest=?1",
        params![digest],
        |r| r.get::<_, i64>(0),
    ) {
        Ok(n) => n > 0,
        Err(_) => false,
    };
    if !registered {
        return false;
    }
    ObjectStore::new(root).read_verified(digest).is_ok()
}

fn has_sufficient_verified_evidence(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    entry_id: &str,
) -> Result<bool, RpcError> {
    let mut stmt = tx
        .prepare(
            "SELECT id,kind,digest FROM memory_evidence \
             WHERE entry_id=?1 AND digest IS NOT NULL AND kind != 'event'",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![entry_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?))
        })
        .map_err(internal)?;
    for row in rows {
        let (_id, kind, digest) = row.map_err(internal)?;
        if !SUFFICIENT_EVIDENCE_KINDS.contains(&kind.as_str()) {
            continue;
        }
        if let Some(d) = digest {
            if cas_digest_verified(tx, root, &d) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn has_independent_verified_evidence(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    entry_id: &str,
    created_by: &str,
) -> Result<bool, RpcError> {
    let mut stmt = tx
        .prepare(
            "SELECT id,kind,digest,origin FROM memory_evidence \
             WHERE entry_id=?1 AND digest IS NOT NULL AND kind IN ('review','experiment','user_confirmation')",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![entry_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(internal)?;
    for row in rows {
        let (_id, _kind, digest, origin) = row.map_err(internal)?;
        if origin.is_empty() || origin == created_by {
            continue;
        }
        if let Some(d) = digest {
            if cas_digest_verified(tx, root, &d) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn entry_json(row: &EntryRow, evidence: Vec<Value>, dependencies: Vec<Value>, dependents: Vec<Value>) -> Value {
    json!({
        "memoryId": row.id,
        "layer": row.layer,
        "key": row.key,
        "version": row.version,
        "kind": row.kind,
        "title": row.title,
        "body": row.body,
        "bodyDigest": row.body_digest,
        "status": row.status,
        "priorStatus": row.prior_status,
        "confidence": row.confidence,
        "swarmId": row.swarm_id,
        "memberId": row.member_id,
        "taskId": row.task_id,
        "projectDigest": row.project_digest,
        "audience": serde_json::from_str::<Value>(&row.audience_json).unwrap_or(Value::Array(vec![])),
        "tags": serde_json::from_str::<Value>(&row.tags_json).unwrap_or(Value::Array(vec![])),
        "source": serde_json::from_str::<Value>(&row.source_json).unwrap_or(Value::Object(Map::new())),
        "provenance": serde_json::from_str::<Value>(&row.provenance_json).unwrap_or(Value::Object(Map::new())),
        "createdBy": row.created_by,
        "updatedBy": row.updated_by,
        "createdAtMs": row.created_at_ms,
        "updatedAtMs": row.updated_at_ms,
        "expiresAtMs": row.expires_at_ms,
        "revalidateAfterMs": row.revalidate_after_ms,
        "lastRevalidatedAtMs": row.last_revalidated_at_ms,
        "revalidationCount": row.revalidation_count,
        "supersededBy": row.superseded_by,
        "evidence": evidence,
        "dependencies": dependencies,
        "dependents": dependents,
    })
}

fn fetch_evidence(tx: &Transaction<'_>, entry_id: &str) -> Result<Vec<Value>, RpcError> {
    let mut stmt = tx
        .prepare(
            "SELECT id,kind,digest,deliverable_id,event_seq,uri,note,origin,verified,created_at_ms \
             FROM memory_evidence WHERE entry_id=?1 ORDER BY created_at_ms",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![entry_id], |r| {
            Ok(json!({
                "evidenceId": r.get::<_, String>(0)?,
                "kind": r.get::<_, String>(1)?,
                "digest": r.get::<_, Option<String>>(2)?,
                "deliverableId": r.get::<_, Option<String>>(3)?,
                "eventSeq": r.get::<_, Option<i64>>(4)?,
                "uri": r.get::<_, Option<String>>(5)?,
                "note": r.get::<_, String>(6)?,
                "origin": r.get::<_, String>(7)?,
                "verified": r.get::<_, i64>(8)? == 1,
                "createdAtMs": r.get::<_, i64>(9)?,
            }))
        })
        .map_err(internal)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(internal)
}

fn fetch_related_entries(
    tx: &Transaction<'_>,
    entry_id: &str,
    as_dependency: bool,
) -> Result<Vec<Value>, RpcError> {
    let sql = if as_dependency {
        "SELECT m.id,m.layer,m.scope_key,m.key,m.version,m.status \
         FROM memory_entries m \
         JOIN memory_dependencies d ON d.entry_id=m.id \
         WHERE d.depends_on_id=?1 \
         ORDER BY m.updated_at_ms DESC"
    } else {
        "SELECT m.id,m.layer,m.scope_key,m.key,m.version,m.status \
         FROM memory_entries m \
         JOIN memory_dependencies d ON d.depends_on_id=m.id \
         WHERE d.entry_id=?1 \
         ORDER BY m.updated_at_ms DESC"
    };
    let mut stmt = tx.prepare(sql).map_err(internal)?;
    let rows = stmt
        .query_map(params![entry_id], |r| {
            Ok(json!({
                "memoryId": r.get::<_, String>(0)?,
                "layer": r.get::<_, String>(1)?,
                "scopeKey": r.get::<_, String>(2)?,
                "key": r.get::<_, String>(3)?,
                "version": r.get::<_, i64>(4)?,
                "status": r.get::<_, String>(5)?,
            }))
        })
        .map_err(internal)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(internal)
}

fn get(tx: &Transaction<'_>, args: &Value) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let row = if let Some(id) = opt_str(object, "memoryId") {
        find_entry_by_id(tx, id)?
    } else {
        let layer = req_str(object, "layer")?;
        let scope = Scope::from_params(tx, layer, object)?;
        let key = req_str(object, "key")?;
        let version = opt_i64(object, "version", 0)?;
        if version > 0 {
            tx.query_row(
                "SELECT id,layer,scope_key,key,version,kind,title,body,body_digest,status,prior_status,confidence,
                        swarm_id,member_id,task_id,project_digest,audience_json,tags_json,source_json,provenance_json,
                        created_by,updated_by,created_at_ms,updated_at_ms,expires_at_ms,revalidate_after_ms,
                        last_revalidated_at_ms,revalidation_count,superseded_by
                 FROM memory_entries WHERE scope_key=?1 AND key=?2 AND version=?3",
                params![scope.scope_key, key, version],
                row_to_entry,
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => not_found("memory entry not found"),
                other => internal(other),
            })?
        } else {
            find_live_entry_by_key(tx, &scope.scope_key, key)?
                .ok_or_else(|| not_found("memory entry not found"))?
        }
    };
    let evidence = fetch_evidence(tx, &row.id)?;
    let dependents = fetch_related_entries(tx, &row.id, true)?;
    let dependencies = fetch_related_entries(tx, &row.id, false)?;
    Ok((entry_json(&row, evidence, dependencies, dependents), Vec::new()))
}

fn list(tx: &Transaction<'_>, args: &Value) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let layer = opt_str(object, "layer");
    let swarm_id = opt_str(object, "swarmId");
    let member_id = opt_str(object, "memberId");
    let task_id = opt_str(object, "taskId");
    let project_digest = opt_str(object, "projectDigest").map(str::to_string);
    let status = opt_str(object, "status");
    let key_prefix = opt_str(object, "keyPrefix");
    let tag = opt_str(object, "tag");
    let include_superseded = object.get("includeSuperseded").and_then(Value::as_bool).unwrap_or(false);
    let limit = opt_i64(object, "limit", 50)?.clamp(1, 200);
    let offset = opt_i64(object, "offset", 0)?.max(0);

    if layer.is_none() && swarm_id.is_none() && project_digest.is_none() {
        return Err(invalid("list requires layer, swarmId or projectDigest scope"));
    }
    if let Some(l) = layer {
        if !is_valid_layer(l) {
            return Err(invalid("unknown layer"));
        }
        // A layer name is not a scope. `agent`/`task`/`swarm` rows only exist inside a
        // swarm and `project` rows only inside one project, so without the owning id the
        // query would dump every tenant's memory - the "no unscoped dump" contract.
        if matches!(l, "agent" | "task" | "swarm") && swarm_id.is_none() {
            return Err(invalid(format!("{l} layer list requires swarmId")));
        }
        if l == "project" && swarm_id.is_none() && project_digest.is_none() {
            return Err(invalid("project layer list requires projectDigest or swarmId"));
        }
    }

    let mut conditions: Vec<&str> = Vec::new();
    let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

    if let Some(l) = layer {
        conditions.push("layer=?");
        params_vec.push(Box::new(l.to_string()));
    }
    if let Some(s) = swarm_id {
        conditions.push("swarm_id=?");
        params_vec.push(Box::new(s.to_string()));
    }
    if let Some(m) = member_id {
        conditions.push("member_id=?");
        params_vec.push(Box::new(m.to_string()));
    }
    if let Some(t) = task_id {
        conditions.push("task_id=?");
        params_vec.push(Box::new(t.to_string()));
    }
    if let Some(d) = project_digest.as_deref() {
        if !valid_64_hex(d) {
            return Err(invalid("projectDigest must be 64 hex"));
        }
        conditions.push("project_digest=?");
        params_vec.push(Box::new(d.to_string()));
    }
    if let Some(st) = status {
        conditions.push("status=?");
        params_vec.push(Box::new(st.to_string()));
    }
    if let Some(prefix) = key_prefix {
        conditions.push("key LIKE ?");
        params_vec.push(Box::new(format!("{prefix}%")));
    }
    if let Some(t) = tag {
        conditions.push("tags_json LIKE ?");
        params_vec.push(Box::new(format!("%\"{}\"%", t.replace('\"', ""))));
    }
    if !include_superseded {
        conditions.push("status != 'superseded'");
    }

    let where_clause = if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    };
    let count_sql = format!("SELECT COUNT(*) FROM memory_entries {}", where_clause);
    let params_refs: Vec<&dyn rusqlite::ToSql> = params_vec.iter().map(|b| b.as_ref()).collect();
    let total: i64 = tx
        .query_row(&count_sql, params_refs.as_slice(), |r| r.get(0))
        .map_err(internal)?;

    let list_sql = format!(
        "SELECT id,layer,scope_key,key,version,kind,title,body_digest,status,prior_status,confidence,
                swarm_id,member_id,task_id,project_digest,tags_json,created_at_ms,updated_at_ms,
                expires_at_ms,revalidate_after_ms,superseded_by
         FROM memory_entries {}
         ORDER BY updated_at_ms DESC LIMIT ? OFFSET ?",
        where_clause
    );
    let mut stmt = tx.prepare(&list_sql).map_err(internal)?;
    let mut bind: Vec<&dyn rusqlite::ToSql> = params_vec.iter().map(|b| b.as_ref()).collect();
    bind.push(&limit);
    bind.push(&offset);
    let rows = stmt
        .query_map(bind.as_slice(), |r| {
            Ok(json!({
                "memoryId": r.get::<_, String>(0)?,
                "layer": r.get::<_, String>(1)?,
                "scopeKey": r.get::<_, String>(2)?,
                "key": r.get::<_, String>(3)?,
                "version": r.get::<_, i64>(4)?,
                "kind": r.get::<_, String>(5)?,
                "title": r.get::<_, String>(6)?,
                "bodyDigest": r.get::<_, String>(7)?,
                "status": r.get::<_, String>(8)?,
                "priorStatus": r.get::<_, Option<String>>(9)?,
                "confidence": r.get::<_, f64>(10)?,
                "swarmId": r.get::<_, Option<String>>(11)?,
                "memberId": r.get::<_, Option<String>>(12)?,
                "taskId": r.get::<_, Option<String>>(13)?,
                "projectDigest": r.get::<_, Option<String>>(14)?,
                "tags": serde_json::from_str::<Value>(&r.get::<_, String>(15)?).unwrap_or(Value::Array(vec![])),
                "createdAtMs": r.get::<_, i64>(16)?,
                "updatedAtMs": r.get::<_, i64>(17)?,
                "expiresAtMs": r.get::<_, Option<i64>>(18)?,
                "revalidateAfterMs": r.get::<_, Option<i64>>(19)?,
                "supersededBy": r.get::<_, Option<String>>(20)?,
            }))
        })
        .map_err(internal)?;
    let entries = rows.collect::<Result<Vec<_>, _>>().map_err(internal)?;
    Ok((json!({ "entries": entries, "total": total }), Vec::new()))
}

fn context(tx: &Transaction<'_>, args: &Value) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let swarm_id = req_str(object, "swarmId")?;
    let member_id = opt_str(object, "memberId");
    let task_id = opt_str(object, "taskId");
    let limit = opt_i64(object, "limit", 20)?.clamp(1, 100);
    swarm_exists(tx, swarm_id)?;

    let project_digest = swarm_project_digest(tx, swarm_id)?;

    let mut conditions: Vec<String> = Vec::new();
    let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

    let mut scope_or = Vec::new();
    if let Some(m) = member_id {
        scope_or.push("(layer='agent' AND member_id=? AND swarm_id=?)".to_string());
        params_vec.push(Box::new(m.to_string()));
        params_vec.push(Box::new(swarm_id.to_string()));
    }
    if let Some(t) = task_id {
        scope_or.push("(layer='task' AND task_id=? AND swarm_id=?)".to_string());
        params_vec.push(Box::new(t.to_string()));
        params_vec.push(Box::new(swarm_id.to_string()));
        scope_or.push("(layer='swarm' AND swarm_id=? AND (audience_json='[]' OR audience_json LIKE ?))".to_string());
        params_vec.push(Box::new(swarm_id.to_string()));
        params_vec.push(Box::new(format!("%\"{}\"%", t)));
    } else if let Some(m) = member_id {
        scope_or.push("(layer='swarm' AND swarm_id=? AND (audience_json='[]' OR audience_json LIKE ?))".to_string());
        params_vec.push(Box::new(swarm_id.to_string()));
        params_vec.push(Box::new(format!("%\"{}\"%", m)));
    } else {
        scope_or.push("(layer='swarm' AND swarm_id=?)".to_string());
        params_vec.push(Box::new(swarm_id.to_string()));
    }
    if let Some(digest) = project_digest.as_ref() {
        scope_or.push("(layer='project' AND project_digest=?)".to_string());
        params_vec.push(Box::new(digest.clone()));
    }
    scope_or.push("(layer='global')".to_string());
    conditions.push(format!("({})", scope_or.join(" OR ")));
    conditions.push("status IN ('discovered','hypothesis','verified','confirmed','promoted','stale')".to_string());

    let where_clause = format!("WHERE {}", conditions.join(" AND "));
    let sql = format!(
        "SELECT id,layer,scope_key,key,version,kind,title,body,body_digest,status,prior_status,confidence,
                swarm_id,member_id,task_id,project_digest,audience_json,tags_json,source_json,provenance_json,
                created_by,updated_by,created_at_ms,updated_at_ms,expires_at_ms,revalidate_after_ms,
                last_revalidated_at_ms,revalidation_count,superseded_by
         FROM memory_entries {}
         ORDER BY CASE WHEN kind IN ('risk','interface_change') THEN 0 ELSE 1 END,
                  confidence DESC,
                  updated_at_ms DESC
         LIMIT ?",
        where_clause
    );
    let mut bind: Vec<&dyn rusqlite::ToSql> = params_vec.iter().map(|b| b.as_ref()).collect();
    bind.push(&limit);
    let mut stmt = tx.prepare(&sql).map_err(internal)?;
    let rows = stmt
        .query_map(bind.as_slice(), |r| {
            let row = row_to_entry(r)?;
            let evidence = fetch_evidence(tx, &row.id).unwrap_or_default();
            let mut obj = entry_json(&row, evidence, Vec::new(), Vec::new());
            if let Value::Object(map) = &mut obj {
                map.insert("needsRevalidation".into(), json!(row.status == "stale"));
                map.remove("dependencies");
                map.remove("dependents");
            }
            Ok(obj)
        })
        .map_err(internal)?;
    let entries = rows.collect::<Result<Vec<_>, _>>().map_err(internal)?;
    Ok((json!({ "entries": entries, "limit": limit, "swarmId": swarm_id }), Vec::new()))
}

fn history(tx: &Transaction<'_>, args: &Value) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let layer = req_str(object, "layer")?;
    let scope = Scope::from_params(tx, layer, object)?;
    let key = req_str(object, "key")?;
    let limit = opt_i64(object, "limit", 50)?.clamp(1, 200);
    let offset = opt_i64(object, "offset", 0)?.max(0);
    let mut stmt = tx
        .prepare(
            "SELECT id,layer,scope_key,key,version,kind,title,body_digest,status,prior_status,confidence,
                    swarm_id,member_id,task_id,project_digest,tags_json,created_at_ms,updated_at_ms,
                    expires_at_ms,revalidate_after_ms,superseded_by
             FROM memory_entries WHERE scope_key=?1 AND key=?2
             ORDER BY version DESC LIMIT ?3 OFFSET ?4",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![scope.scope_key, key, limit, offset], |r| {
            Ok(json!({
                "memoryId": r.get::<_, String>(0)?,
                "layer": r.get::<_, String>(1)?,
                "scopeKey": r.get::<_, String>(2)?,
                "key": r.get::<_, String>(3)?,
                "version": r.get::<_, i64>(4)?,
                "kind": r.get::<_, String>(5)?,
                "title": r.get::<_, String>(6)?,
                "bodyDigest": r.get::<_, String>(7)?,
                "status": r.get::<_, String>(8)?,
                "priorStatus": r.get::<_, Option<String>>(9)?,
                "confidence": r.get::<_, f64>(10)?,
                "swarmId": r.get::<_, Option<String>>(11)?,
                "memberId": r.get::<_, Option<String>>(12)?,
                "taskId": r.get::<_, Option<String>>(13)?,
                "projectDigest": r.get::<_, Option<String>>(14)?,
                "tags": serde_json::from_str::<Value>(&r.get::<_, String>(15)?).unwrap_or(Value::Array(vec![])),
                "createdAtMs": r.get::<_, i64>(16)?,
                "updatedAtMs": r.get::<_, i64>(17)?,
                "expiresAtMs": r.get::<_, Option<i64>>(18)?,
                "revalidateAfterMs": r.get::<_, Option<i64>>(19)?,
                "supersededBy": r.get::<_, Option<String>>(20)?,
            }))
        })
        .map_err(internal)?;
    let entries = rows.collect::<Result<Vec<_>, _>>().map_err(internal)?;
    Ok((json!({ "entries": entries }), Vec::new()))
}

fn verify_entry(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    args: &Value,
    now: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let id = req_str(object, "memoryId")?;
    let mut row = find_entry_by_id(tx, id)?;
    if !matches!(row.status.as_str(), "discovered" | "hypothesis" | "verified" | "confirmed" | "promoted" | "stale") {
        return Err(conflict("entry cannot be verified in its current state"));
    }
    let updated_by = opt_str(object, "updatedBy").unwrap_or("operator");
    if object.get("evidence").is_some() {
        attach_evidence_from_params(tx, root, id, Some(&args["evidence"]), now)?;
    }
    if row.status == "stale" {
        // stale must go through revalidate
        return Err(conflict("stale entry must be revalidated, not verified"));
    }
    let sufficient = has_sufficient_verified_evidence(tx, root, id)?;
    if !sufficient {
        return Err(conflict(
            "verify requires at least one CAS-backed evidence item (object, deliverable, test, code, document, review, experiment or user_confirmation)",
        ));
    }
    let became_verified = matches!(row.status.as_str(), "discovered" | "hypothesis");
    let new_status = if became_verified {
        "verified".to_string()
    } else {
        row.status.clone()
    };
    let new_confidence = row.confidence.max(0.75);
    if became_verified || new_confidence != row.confidence {
        tx.execute(
            "UPDATE memory_entries SET status=?, confidence=?, updated_by=?, updated_at_ms=? WHERE id=?",
            params![new_status, new_confidence, updated_by, now, id],
        )
        .map_err(internal)?;
        row.status = new_status.clone();
        row.confidence = new_confidence;
        row.updated_at_ms = now;
    }
    let mut ev = NewEvent::new(
        "memory.verified",
        json!({
            "memoryId": id,
            "layer": &row.layer,
            "key": &row.key,
            "version": row.version,
            "status": new_status,
            "confidence": new_confidence,
        }),
    );
    ev.swarm_id = row.swarm_id.clone();
    ev.task_id = row.task_id.clone();
    Ok((json!({ "memoryId": id, "status": new_status, "confidence": new_confidence }), vec![ev]))
}

fn confirm_entry(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    args: &Value,
    now: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let id = req_str(object, "memoryId")?;
    let row = find_entry_by_id(tx, id)?;
    if !matches!(row.status.as_str(), "verified" | "confirmed" | "promoted") {
        return Err(conflict("confirm requires verified entry"));
    }
    let updated_by = opt_str(object, "updatedBy").unwrap_or("operator");
    if object.get("evidence").is_some() {
        attach_evidence_from_params(tx, root, id, Some(&args["evidence"]), now)?;
    }
    let sufficient = has_independent_verified_evidence(tx, root, id, &row.created_by)?;
    if !sufficient {
        return Err(conflict(
            "confirm requires independent CAS-backed evidence (review, experiment or user_confirmation) from a different origin",
        ));
    }
    let new_status = "confirmed";
    let new_confidence = row.confidence.max(0.9);
    tx.execute(
        "UPDATE memory_entries SET status=?, confidence=?, updated_by=?, updated_at_ms=? WHERE id=?",
        params![new_status, new_confidence, updated_by, now, id],
    )
    .map_err(internal)?;
    let mut ev = NewEvent::new(
        "memory.confirmed",
        json!({
            "memoryId": id,
            "layer": &row.layer,
            "key": &row.key,
            "version": row.version,
            "status": new_status,
            "confidence": new_confidence,
        }),
    );
    ev.swarm_id = row.swarm_id.clone();
    ev.task_id = row.task_id.clone();
    Ok((json!({ "memoryId": id, "status": new_status, "confidence": new_confidence }), vec![ev]))
}

/// Resolves the scope a promoted entry lands in.
///
/// `task`/`swarm` targets stay inside the source swarm unless the caller names a
/// different one; `project` derives its isolation digest from the source swarm's
/// project root (an explicit `projectDigest` must match); `global` is unscoped;
/// `agent` is never a promotion target (private memory is written, not promoted).
fn resolve_target_scope(
    tx: &Transaction<'_>,
    target_layer: &str,
    object: &Map<String, Value>,
    source: &EntryRow,
) -> Result<Scope, RpcError> {
    match target_layer {
        "task" | "swarm" => {
            let mut merged = object.clone();
            if !merged.contains_key("swarmId") {
                if let Some(swarm) = source.swarm_id.as_deref() {
                    merged.insert("swarmId".into(), json!(swarm));
                }
            }
            if target_layer == "task" && !merged.contains_key("taskId") {
                return Err(invalid("task promotion requires taskId"));
            }
            Scope::from_params(tx, target_layer, &merged)
        }
        "project" => {
            let derived = swarm_project_digest(tx, source.swarm_id.as_deref().unwrap_or(""))?;
            let digest = match opt_str(object, "projectDigest") {
                Some(provided) => {
                    if !valid_64_hex(provided) {
                        return Err(invalid("projectDigest must be 64 hex characters"));
                    }
                    match derived.as_deref() {
                        Some(expected) if expected != provided => {
                            return Err(conflict(
                                "provided projectDigest does not match source swarm project",
                            ))
                        }
                        _ => provided.to_string(),
                    }
                }
                None => derived.ok_or_else(|| {
                    conflict("source swarm has no projectRoot for project promotion")
                })?,
            };
            Ok(Scope {
                layer: "project".into(),
                scope_key: scope_key("project", None, None, None, Some(&digest)),
                swarm_id: None,
                member_id: None,
                task_id: None,
                project_digest: Some(digest),
            })
        }
        "global" => Ok(Scope {
            layer: "global".into(),
            scope_key: scope_key("global", None, None, None, None),
            swarm_id: None,
            member_id: None,
            task_id: None,
            project_digest: None,
        }),
        "agent" => Err(invalid("agent memory is written directly, never promoted into")),
        other => Err(invalid(format!("unknown memory layer: {other}"))),
    }
}

fn promote_entry(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    args: &Value,
    now: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let id = req_str(object, "memoryId")?;
    let source = find_entry_by_id(tx, id)?;
    if !matches!(source.status.as_str(), "verified" | "confirmed" | "promoted") {
        return Err(conflict("promotion requires verified, confirmed or promoted entry"));
    }
    if !has_sufficient_verified_evidence(tx, root, id)? {
        return Err(conflict("promotion requires verified CAS-backed evidence"));
    }
    let target_layer = req_str(object, "targetLayer")?;
    if !matches!(
        (source.layer.as_str(), target_layer),
        ("agent", "task") | ("task", "swarm") | ("swarm", "project") | ("project", "global")
    ) {
        return Err(conflict(format!(
            "cannot promote {} layer to {} layer; only adjacent promotions allowed",
            source.layer, target_layer
        )));
    }

    // Resolve the target scope. Project and global layers carry no swarm/member
    // identity, so they are resolved directly instead of through the caller's scope ids.
    let target_scope = resolve_target_scope(tx, target_layer, object, &source)?;

    let target_key = opt_str(object, "targetKey").unwrap_or(&source.key).to_string();
    if !is_valid_key(&target_key) {
        return Err(invalid("targetKey invalid"));
    }

    // Global de-identification check.
    if target_layer == "global" {
        let deidentified = object
            .get("deidentified")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !deidentified {
            return Err(invalid("global promotion requires deidentified acknowledgment"));
        }
        let issues = deidentification_issues(tx, root, &source.title, &source.body)?;
        if !issues.is_empty() {
            return Err(deidentification_error(&issues));
        }
    }

    // Idempotency: identical promoted body already live in target scope.
    if let Some(existing) = find_live_entry_by_key(tx, &target_scope.scope_key, &target_key)? {
        if existing.body_digest == source.body_digest {
            return Ok((
                json!({
                    "memoryId": existing.id,
                    "layer": existing.layer,
                    "key": existing.key,
                    "version": existing.version,
                    "status": existing.status,
                    "deduplicated": true,
                }),
                Vec::new(),
            ));
        }
    }

    let target_version = next_version(tx, &target_scope.scope_key, &target_key);
    let target_id = format!("mem-{}", uuid_v4());
    let confidence = source.confidence.max(0.75);
    let expires_at_ms = if object.contains_key("expiresAtMs") {
        let v = opt_i64(object, "expiresAtMs", 0)?;
        if v > 0 { Some(v) } else { None }
    } else {
        source.expires_at_ms
    };
    let revalidate_after_ms = if object.contains_key("revalidateAfterMs") {
        let v = opt_i64(object, "revalidateAfterMs", 0)?;
        if v > 0 { Some(v) } else { None }
    } else {
        source.revalidate_after_ms
    };
    let audience = if object.contains_key("audience") {
        string_list(object.get("audience"), "audience", MAX_AUDIENCE_IDS)?
    } else {
        serde_json::from_str::<Vec<String>>(&source.audience_json).unwrap_or_default()
    };
    let tags = if object.contains_key("tags") {
        string_list(object.get("tags"), "tags", MAX_TAGS)?
    } else {
        serde_json::from_str::<Vec<String>>(&source.tags_json).unwrap_or_default()
    };
    let provenance = json!({
        "sourceEntryId": id,
        "sourceVersion": source.version,
        "sourceLayer": source.layer,
        "sourceDigest": source.body_digest,
        "promotedAtMs": now,
    });

    // If a live entry with the same key but different body exists in target scope, supersede
    // it and invalidate what was built on that older copy: keeping its dependents verified
    // would leave knowledge derived from a claim the scope no longer stands behind.
    let mut events = Vec::new();
    if let Some(old) = find_live_entry_by_key(tx, &target_scope.scope_key, &target_key)? {
        if old.body_digest != source.body_digest {
            supersede_entry(tx, &old.id, &target_id, now)?;
            mark_dependents_stale(tx, &old.id, now, &mut events, "dependency_superseded")?;
        }
    }

    tx.execute(
        "INSERT INTO memory_entries(
            id,layer,scope_key,key,version,kind,title,body,body_digest,status,confidence,
            swarm_id,member_id,task_id,project_digest,audience_json,tags_json,source_json,provenance_json,
            created_by,updated_by,created_at_ms,updated_at_ms,expires_at_ms,revalidate_after_ms
        ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?20,?21,?21,?22,?23)",
        params![
            target_id,
            target_scope.layer,
            target_scope.scope_key,
            target_key,
            target_version,
            source.kind,
            source.title,
            source.body,
            source.body_digest,
            "promoted",
            confidence,
            target_scope.swarm_id,
            target_scope.member_id,
            target_scope.task_id,
            target_scope.project_digest,
            json!(audience).to_string(),
            json!(tags).to_string(),
            source.source_json.to_string(),
            provenance.to_string(),
            source.updated_by,
            now,
            expires_at_ms,
            revalidate_after_ms,
        ],
    )
    .map_err(internal)?;

    // Copy evidence rows, re-checking CAS.
    copy_evidence(tx, root, id, &target_id, now)?;

    let mut ev = NewEvent::new(
        "memory.promoted",
        json!({
            "sourceMemoryId": id,
            "targetMemoryId": &target_id,
            "fromLayer": &source.layer,
            "toLayer": target_layer,
            "key": &target_key,
            "version": target_version,
            "bodyDigest": &source.body_digest,
        }),
    );
    ev.swarm_id = target_scope.swarm_id.clone().or(source.swarm_id.clone());
    ev.task_id = target_scope.task_id.clone().or(source.task_id.clone());
    events.push(ev);
    Ok((
        json!({
            "memoryId": target_id,
            "layer": target_layer,
            "key": target_key,
            "version": target_version,
            "status": "promoted",
            "confidence": confidence,
        }),
        events,
    ))
}

fn copy_evidence(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    source_id: &str,
    target_id: &str,
    now: i64,
) -> Result<(), RpcError> {
    let mut stmt = tx
        .prepare(
            "SELECT kind,digest,deliverable_id,event_seq,uri,note,origin FROM memory_evidence WHERE entry_id=?1",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![source_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })
        .map_err(internal)?;
    for row in rows {
        let (kind, digest, deliverable_id, event_seq, uri, note, origin) = row.map_err(internal)?;
        let verified = match &digest {
            Some(d) => i64::from(cas_digest_verified(tx, root, d)),
            None => 0,
        };
        let id = format!("mev-{}", uuid_v4());
        tx.execute(
            "INSERT INTO memory_evidence(id,entry_id,kind,digest,deliverable_id,event_seq,uri,note,origin,verified,created_at_ms) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                id, target_id, kind, digest, deliverable_id, event_seq, uri, note, origin, verified, now,
            ],
        )
        .map_err(internal)?;
    }
    Ok(())
}

fn supersede_entry(tx: &Transaction<'_>, old_id: &str, new_id: &str, now: i64) -> Result<(), RpcError> {
    tx.execute(
        "UPDATE memory_entries SET status='superseded', superseded_by=?, updated_at_ms=? WHERE id=?",
        params![new_id, now, old_id],
    )
    .map_err(internal)?;
    Ok(())
}

fn reject_entry(
    tx: &Transaction<'_>,
    args: &Value,
    now: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let id = req_str(object, "memoryId")?;
    let row = find_entry_by_id(tx, id)?;
    if !matches!(row.status.as_str(), "discovered" | "hypothesis" | "verified" | "confirmed" | "stale") {
        return Err(conflict("entry cannot be rejected in its current state"));
    }
    let reason = req_str(object, "reason")?;
    if reason.len() > MAX_REASON_LEN {
        return Err(invalid("reason too long"));
    }
    let updated_by = opt_str(object, "updatedBy").unwrap_or("operator");
    tx.execute(
        "UPDATE memory_entries SET status='rejected', updated_by=?, updated_at_ms=? WHERE id=?",
        params![updated_by, now, id],
    )
    .map_err(internal)?;
    let mut events = Vec::new();
    mark_dependents_stale(tx, id, now, &mut events, "dependency_invalidated")?;
    let mut ev = NewEvent::new(
        "memory.rejected",
        json!({
            "memoryId": id,
            "layer": &row.layer,
            "key": &row.key,
            "version": row.version,
            "reason": reason,
        }),
    );
    ev.swarm_id = row.swarm_id.clone();
    ev.task_id = row.task_id.clone();
    events.push(ev);
    Ok((json!({ "memoryId": id, "status": "rejected" }), events))
}

fn revoke_entry(
    tx: &Transaction<'_>,
    args: &Value,
    now: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let id = req_str(object, "memoryId")?;
    let row = find_entry_by_id(tx, id)?;
    if status_is_terminal(&row.status) || row.status == "superseded" {
        return Err(conflict("entry is already terminal"));
    }
    let reason = req_str(object, "reason")?;
    if reason.len() > MAX_REASON_LEN {
        return Err(invalid("reason too long"));
    }
    let updated_by = opt_str(object, "updatedBy").unwrap_or("operator");
    tx.execute(
        "UPDATE memory_entries SET status='revoked', updated_by=?, updated_at_ms=? WHERE id=?",
        params![updated_by, now, id],
    )
    .map_err(internal)?;
    let mut events = Vec::new();
    mark_dependents_stale(tx, id, now, &mut events, "dependency_invalidated")?;
    let mut ev = NewEvent::new(
        "memory.revoked",
        json!({
            "memoryId": id,
            "layer": &row.layer,
            "key": &row.key,
            "version": row.version,
            "reason": reason,
        }),
    );
    ev.swarm_id = row.swarm_id.clone();
    ev.task_id = row.task_id.clone();
    events.push(ev);
    Ok((json!({ "memoryId": id, "status": "revoked" }), events))
}

fn expire_entry(
    tx: &Transaction<'_>,
    args: &Value,
    now: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let id = req_str(object, "memoryId")?;
    let row = find_entry_by_id(tx, id)?;
    if !status_is_live(&row.status) && row.status != "stale" {
        return Err(conflict("entry cannot be expired in its current state"));
    }
    let updated_by = opt_str(object, "updatedBy").unwrap_or("operator");
    tx.execute(
        "UPDATE memory_entries SET status='expired', prior_status=?, updated_by=?, updated_at_ms=? WHERE id=?",
        params![row.status, updated_by, now, id],
    )
    .map_err(internal)?;
    let mut events = Vec::new();
    // Expiry invalidates what depended on the entry, exactly like a revoke.
    mark_dependents_stale(tx, id, now, &mut events, "dependency_expired")?;
    let mut ev = NewEvent::new(
        "memory.expired",
        json!({
            "memoryId": id,
            "layer": &row.layer,
            "key": &row.key,
            "version": row.version,
            "priorStatus": &row.status,
        }),
    );
    ev.swarm_id = row.swarm_id.clone();
    ev.task_id = row.task_id.clone();
    events.push(ev);
    Ok((json!({ "memoryId": id, "status": "expired" }), events))
}

fn revalidate_entry(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    args: &Value,
    now: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let id = req_str(object, "memoryId")?;
    let row = find_entry_by_id(tx, id)?;
    if !matches!(row.status.as_str(), "stale" | "expired" | "verified" | "confirmed" | "promoted") {
        return Err(conflict("entry cannot be revalidated in its current state"));
    }
    let updated_by = opt_str(object, "updatedBy").unwrap_or("operator");

    if !has_sufficient_verified_evidence(tx, root, id)? {
        return Err(conflict("revalidation failed: CAS-backed evidence is missing or no longer verifies"));
    }

    // Check all declared dependencies are still able to carry the claim: a dependency
    // that is terminal, superseded, stale, or still unverified is not proof. Restoring
    // knowledge whose stated dependency has fallen back to a hypothesis would let an
    // unverified claim climb back to `verified` through the side door.
    let mut stmt = tx
        .prepare(
            "SELECT m.id,m.status FROM memory_entries m \
             JOIN memory_dependencies d ON d.depends_on_id=m.id WHERE d.entry_id=?1",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(internal)?;
    let mut dead = Vec::new();
    for row in rows {
        let (dep_id, status) = row.map_err(internal)?;
        if !matches!(status.as_str(), "verified" | "confirmed" | "promoted") {
            dead.push(dep_id);
        }
    }
    // A promoted copy borrows its standing from the entry it was promoted from. If that
    // source was withdrawn, refuted, or pushed back to an unverified status by a content
    // edit, the broader-layer copy must not restore itself on the strength of the proof it
    // inherited at promotion time.
    let source_id = serde_json::from_str::<Value>(&row.provenance_json)
        .ok()
        .and_then(|v| {
            v.get("sourceEntryId")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    if let Some(source_id) = source_id {
        let source_status: Option<String> = tx
            .query_row(
                "SELECT status FROM memory_entries WHERE id=?1",
                params![source_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        if source_status
            .as_deref()
            .is_some_and(|s| !matches!(s, "verified" | "confirmed" | "promoted"))
        {
            dead.push(source_id);
        }
    }
    if !dead.is_empty() {
        return Err(conflict(format!(
            "revalidation failed: dependencies are invalid: {}",
            dead.join(", ")
        )));
    }

    // A stale/expired row returns to the status it held before it fell out of circulation.
    // A row that is still live (a periodic health check, or one restored after the proof came
    // back) keeps the standing it already earned, so rechecking never pushes a promoted copy
    // back a layer.
    let target_status = match (row.prior_status.as_deref(), row.status.as_str()) {
        (Some(prior), _) if status_is_live(prior) => prior,
        (_, s @ ("verified" | "confirmed" | "promoted")) => s,
        _ => "verified",
    };
    tx.execute(
        "UPDATE memory_entries SET status=?, prior_status=NULL, updated_by=?, updated_at_ms=?, last_revalidated_at_ms=?, revalidation_count=revalidation_count+1 WHERE id=?",
        params![target_status, updated_by, now, now, id],
    )
    .map_err(internal)?;
    let mut ev = NewEvent::new(
        "memory.revalidated",
        json!({
            "memoryId": id,
            "layer": &row.layer,
            "key": &row.key,
            "version": row.version,
            "status": target_status,
        }),
    );
    ev.swarm_id = row.swarm_id.clone();
    ev.task_id = row.task_id.clone();
    Ok((json!({ "memoryId": id, "status": target_status }), vec![ev]))
}

fn edit_entry(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    args: &Value,
    now: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let id = req_str(object, "memoryId")?;
    let old = find_entry_by_id(tx, id)?;
    if status_is_terminal(&old.status) || old.status == "superseded" {
        return Err(conflict("cannot edit a terminal/superseded entry"));
    }
    let title = opt_str(object, "title").unwrap_or(&old.title).to_string();
    if title.len() > MAX_TITLE_LEN {
        return Err(invalid("title too long"));
    }
    let body = opt_str(object, "body").unwrap_or(&old.body).to_string();
    if body.is_empty() || body.len() > MAX_BODY_BYTES {
        return Err(invalid("body invalid"));
    }
    let body_digest = sha256_hex(body.as_bytes());
    let kind = opt_str(object, "kind").unwrap_or(&old.kind).to_string();
    let updated_by = opt_str(object, "updatedBy").unwrap_or("operator");
    let tags = if object.contains_key("tags") {
        string_list(object.get("tags"), "tags", MAX_TAGS)?
    } else {
        serde_json::from_str::<Vec<String>>(&old.tags_json).unwrap_or_default()
    };
    let audience = if object.contains_key("audience") {
        string_list(object.get("audience"), "audience", MAX_AUDIENCE_IDS)?
    } else {
        serde_json::from_str::<Vec<String>>(&old.audience_json).unwrap_or_default()
    };
    let expires_at_ms = if object.contains_key("expiresAtMs") {
        let v = opt_i64(object, "expiresAtMs", 0)?;
        if v > 0 { Some(v) } else { None }
    } else {
        old.expires_at_ms
    };
    let revalidate_after_ms = if object.contains_key("revalidateAfterMs") {
        let v = opt_i64(object, "revalidateAfterMs", 0)?;
        if v > 0 { Some(v) } else { None }
    } else {
        old.revalidate_after_ms
    };

    let new_version = old.version + 1;
    let new_id = format!("mem-{}", uuid_v4());
    let content_changed = title != old.title || body_digest != old.body_digest;

    // The artifacts attached to a version were checked against *that* wording, so changing
    // the claim voids the proof: the new version falls back to an unverified status and the
    // old evidence rows stay on the superseded version. It reaches `verified` again only by
    // carrying fresh evidence in this same call, and `confirmed`/`promoted` are never
    // inherited - they have to be re-earned on the corrected text. A metadata-only
    // correction (tags, audience, kind, expiry) leaves the claim intact and keeps the status
    // while the CAS evidence still verifies.
    if old.layer == "global" {
        // `memory.capture` and `memory.promote` screen the global layer; an edit is the same
        // door. Without this a de-identified entry could be re-identified after approval.
        let issues = deidentification_issues(tx, root, &title, &body)?;
        if !issues.is_empty() {
            return Err(deidentification_error(&issues));
        }
    }
    let mut status = if old.status == "discovered" {
        "discovered".to_string()
    } else {
        "hypothesis".to_string()
    };
    let mut confidence = default_confidence(&status);
    if !content_changed
        && matches!(old.status.as_str(), "verified" | "confirmed" | "promoted")
        && has_sufficient_verified_evidence(tx, root, id)?
    {
        status = old.status.clone();
        confidence = old.confidence;
    }

    let mut events = Vec::new();
    supersede_entry(tx, id, &new_id, now)?;
    if content_changed {
        mark_dependents_stale(tx, id, now, &mut events, "dependency_superseded")?;
    }
    // Declared dependencies of the previous version are re-declared by the corrected one;
    // dropping them would silently unhook the invalidation graph.
    let carried_dependencies: Vec<String> = {
        let mut stmt = tx
            .prepare("SELECT depends_on_id FROM memory_dependencies WHERE entry_id=?1")
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![id], |r| r.get::<_, String>(0))
            .map_err(internal)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(internal)?
    };

    tx.execute(
        "INSERT INTO memory_entries(
            id,layer,scope_key,key,version,kind,title,body,body_digest,status,confidence,
            swarm_id,member_id,task_id,project_digest,audience_json,tags_json,source_json,provenance_json,
            created_by,updated_by,created_at_ms,updated_at_ms,expires_at_ms,revalidate_after_ms
        ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?22,?23,?24)",
        params![
            new_id,
            old.layer,
            old.scope_key,
            old.key,
            new_version,
            kind,
            title,
            body,
            body_digest,
            status,
            confidence,
            old.swarm_id,
            old.member_id,
            old.task_id,
            old.project_digest,
            json!(audience).to_string(),
            json!(tags).to_string(),
            old.source_json.to_string(),
            json!({"editedFromEntryId": id, "editedFromVersion": old.version, "editedAtMs": now}).to_string(),
            old.created_by,
            updated_by,
            now,
            expires_at_ms,
            revalidate_after_ms,
        ],
    )
    .map_err(internal)?;

    for depends_on_id in &carried_dependencies {
        tx.execute(
            "INSERT OR IGNORE INTO memory_dependencies(entry_id,depends_on_id,created_at_ms) VALUES(?1,?2,?3)",
            params![new_id, depends_on_id, now],
        )
        .map_err(internal)?;
    }
    // What depended on the previous version now depends on the corrected row. Leaving the
    // edge on the superseded id would dead-end the chain: `memory.revalidate` refuses a
    // superseded dependency, so the dependent could never be restored.
    tx.execute(
        "UPDATE memory_dependencies SET depends_on_id=?2 WHERE depends_on_id=?1",
        params![id, new_id],
    )
    .map_err(internal)?;

    if !content_changed {
        copy_evidence(tx, root, id, &new_id, now)?;
    }
    if object.get("evidence").is_some() {
        attach_evidence_from_params(tx, root, &new_id, Some(&args["evidence"]), now)?;
        // Fresh proof only ever earns `verified`; confirm/promote stay explicit steps.
        if matches!(status.as_str(), "discovered" | "hypothesis")
            && has_sufficient_verified_evidence(tx, root, &new_id)?
        {
            status = "verified".to_string();
            confidence = confidence.max(0.75);
            tx.execute(
                "UPDATE memory_entries SET status=?, confidence=? WHERE id=?",
                params![status, confidence, new_id],
            )
            .map_err(internal)?;
        }
    }

    if let Some(deps) = object.get("dependencies") {
        add_dependencies(tx, &new_id, deps, now, &mut events)?;
    }

    let mut ev = NewEvent::new(
        "memory.updated",
        json!({
            "memoryId": new_id,
            "previousMemoryId": id,
            "layer": &old.layer,
            "key": &old.key,
            "version": new_version,
            "status": status,
            "previousStatus": &old.status,
            "confidence": confidence,
            "bodyDigest": &body_digest,
            "contentChanged": content_changed,
        }),
    );
    ev.swarm_id = old.swarm_id.clone();
    ev.task_id = old.task_id.clone();
    events.push(ev);
    Ok((
        json!({
            "memoryId": new_id,
            "previousMemoryId": id,
            "key": old.key,
            "version": new_version,
            "status": status,
            "confidence": confidence,
            "contentChanged": content_changed,
        }),
        events,
    ))
}

fn delete_entry(
    tx: &Transaction<'_>,
    args: &Value,
    now: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let id = req_str(object, "memoryId")?;
    let row = find_entry_by_id(tx, id)?;
    let mut events = Vec::new();
    mark_dependents_stale(tx, id, now, &mut events, "dependency_deleted")?;
    // `depends_on_id` deliberately has no cascade: drop inbound edges explicitly so
    // dependents keep their row (already marked stale above) and the target can go.
    tx.execute("DELETE FROM memory_dependencies WHERE depends_on_id=?1", params![id])
        .map_err(internal)?;
    let mut ev = NewEvent::new(
        "memory.deleted",
        json!({
            "memoryId": id,
            "layer": &row.layer,
            "key": &row.key,
            "version": row.version,
            "bodyDigest": &row.body_digest,
        }),
    );
    ev.swarm_id = row.swarm_id.clone();
    ev.task_id = row.task_id.clone();
    events.push(ev);
    tx.execute("DELETE FROM memory_entries WHERE id=?", params![id])
        .map_err(internal)?;
    Ok((json!({ "memoryId": id, "deleted": true }), events))
}

fn depend_entry(
    tx: &Transaction<'_>,
    args: &Value,
    now: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(args)?;
    let id = req_str(object, "memoryId")?;
    let depends_on_id = req_str(object, "dependsOnId")?;
    let remove = object.get("remove").and_then(Value::as_bool).unwrap_or(false);
    if id == depends_on_id {
        return Err(invalid("entry cannot depend on itself"));
    }
    let row = find_entry_by_id(tx, id)?;
    let _dep = find_entry_by_id(tx, depends_on_id)?;
    if remove {
        tx.execute(
            "DELETE FROM memory_dependencies WHERE entry_id=?1 AND depends_on_id=?2",
            params![id, depends_on_id],
        )
        .map_err(internal)?;
        Ok((json!({ "memoryId": id, "dependsOnId": depends_on_id, "removed": true }), Vec::new()))
    } else {
        // Cycle check: walk dependencies of depends_on_id looking for id.
        let mut visited = HashSet::new();
        let mut stack = vec![depends_on_id.to_string()];
        while let Some(current) = stack.pop() {
            if !visited.insert(current.clone()) {
                continue;
            }
            if current == id {
                return Err(conflict("dependency would create a cycle"));
            }
            let mut stmt = tx
                .prepare("SELECT depends_on_id FROM memory_dependencies WHERE entry_id=?1")
                .map_err(internal)?;
            let rows = stmt
                .query_map(params![current], |r| r.get::<_, String>(0))
                .map_err(internal)?;
            for dep in rows {
                stack.push(dep.map_err(internal)?);
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO memory_dependencies(entry_id,depends_on_id,created_at_ms) VALUES(?1,?2,?3)",
            params![id, depends_on_id, now],
        )
        .map_err(internal)?;
        let mut ev = NewEvent::new(
            "memory.dependency_added",
            json!({
                "memoryId": id,
                "dependsOnId": depends_on_id,
                "layer": &row.layer,
                "key": &row.key,
                "version": row.version,
            }),
        );
        ev.swarm_id = row.swarm_id.clone();
        ev.task_id = row.task_id.clone();
        Ok((json!({ "memoryId": id, "dependsOnId": depends_on_id, "added": true }), vec![ev]))
    }
}

/// One `memory_entries` row as needed by the invalidation cascade.
struct DependentRow {
    id: String,
    status: String,
    layer: String,
    key: String,
    version: i64,
    swarm_id: Option<String>,
    task_id: Option<String>,
}

/// Entries whose claim was derived from `id`: declared dependencies, plus the promoted
/// copies that carried the entry into a broader layer (`provenance.sourceEntryId`).
/// Rows are collected before any update so the cascade never mutates through the
/// statement that is reading the same table.
fn collect_dependents(
    tx: &Transaction<'_>,
    id: &str,
) -> Result<Vec<DependentRow>, RpcError> {
    const SELECT_COLUMNS: &str = "SELECT id,status,layer,key,version,swarm_id,task_id \
        FROM memory_entries WHERE status IN ('verified','confirmed','promoted') AND (";
    let mut rows: Vec<DependentRow> = Vec::new();
    for sql in [
        format!("{SELECT_COLUMNS} EXISTS(SELECT 1 FROM memory_dependencies d \
                  WHERE d.entry_id=memory_entries.id AND d.depends_on_id=?1))"),
        format!("{SELECT_COLUMNS} json_extract(provenance_json,'$.sourceEntryId')=?1)"),
    ] {
        let mut stmt = tx.prepare(&sql).map_err(internal)?;
        let found = stmt
            .query_map(params![id], |r| {
                Ok(DependentRow {
                    id: r.get::<_, String>(0)?,
                    status: r.get::<_, String>(1)?,
                    layer: r.get::<_, String>(2)?,
                    key: r.get::<_, String>(3)?,
                    version: r.get::<_, i64>(4)?,
                    swarm_id: r.get::<_, Option<String>>(5)?,
                    task_id: r.get::<_, Option<String>>(6)?,
                })
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows.extend(found);
    }
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    rows.dedup_by(|a, b| a.id == b.id);
    Ok(rows)
}

fn mark_dependents_stale(
    tx: &Transaction<'_>,
    root_id: &str,
    now: i64,
    events: &mut Vec<NewEvent>,
    reason: &str,
) -> Result<(), RpcError> {
    let mut queue: Vec<String> = vec![root_id.to_string()];
    let mut visited = HashSet::new();
    while let Some(id) = queue.pop() {
        if !visited.insert(id.clone()) {
            continue;
        }
        for dep in collect_dependents(tx, &id)? {
            let DependentRow { id: dep_id, status, layer, key, version, swarm_id, task_id } = dep;
            if !matches!(status.as_str(), "verified" | "confirmed" | "promoted") {
                continue;
            }
            if events.len() >= MAX_CASCADE_STALE {
                continue;
            }
            tx.execute(
                "UPDATE memory_entries SET status='stale', prior_status=?, updated_by='runtime', updated_at_ms=? WHERE id=?",
                params![status, now, dep_id],
            )
            .map_err(internal)?;
            let mut ev = NewEvent::new(
                "memory.stale",
                json!({
                    "memoryId": dep_id,
                    "layer": layer,
                    "key": key,
                    "version": version,
                    "reason": reason,
                    "dueTo": id,
                }),
            );
            ev.swarm_id = swarm_id;
            ev.task_id = task_id;
            events.push(ev);
            queue.push(dep_id);
        }
    }
    Ok(())
}

fn add_dependencies(
    tx: &Transaction<'_>,
    entry_id: &str,
    deps_value: &Value,
    now: i64,
    events: &mut Vec<NewEvent>,
) -> Result<(), RpcError> {
    let arr = deps_value
        .as_array()
        .ok_or_else(|| invalid("dependencies must be an array of memory ids"))?;
    for item in arr {
        let dep_id = item
            .as_str()
            .ok_or_else(|| invalid("dependency must be a memory id string"))?;
        find_entry_by_id(tx, dep_id)?;
        tx.execute(
            "INSERT OR REPLACE INTO memory_dependencies(entry_id,depends_on_id,created_at_ms) VALUES(?1,?2,?3)",
            params![entry_id, dep_id, now],
        )
        .map_err(internal)?;
        events.push(NewEvent::new(
            "memory.dependency_added",
            json!({"memoryId": entry_id, "dependsOnId": dep_id}),
        ));
    }
    Ok(())
}

/// Sweeps expiry/revalidation-due entries. Called by the engine sweep loop.
pub fn sweep_due(
    tx: &Transaction<'_>,
    now: i64,
    events: &mut Vec<NewEvent>,
) -> Result<usize, RpcError> {
    let mut count = 0usize;

    // Expiry: live or stale entries whose expires_at_ms has passed. Rows are read
    // up front because each transition cascades staleness through the dependency
    // graph, and mutating while a statement on the same table is active is not safe.
    let expiring = {
        let mut stmt = tx
            .prepare(
                "SELECT id,status,layer,key,version,swarm_id,task_id FROM memory_entries \
                 WHERE expires_at_ms IS NOT NULL AND expires_at_ms <= ?1 \
                 AND status IN ('discovered','hypothesis','verified','confirmed','promoted','stale') \
                 ORDER BY expires_at_ms LIMIT ?2",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![now, MAX_SWEEP_EVENTS as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                ))
            })
            .map_err(internal)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(internal)?
    };
    for (id, status, layer, key, version, swarm_id, task_id) in expiring {
        if count >= MAX_SWEEP_EVENTS {
            break;
        }
        tx.execute(
            "UPDATE memory_entries SET status='expired', prior_status=?, updated_by='runtime', updated_at_ms=? WHERE id=?",
            params![status, now, id],
        )
        .map_err(internal)?;
        let mut ev = NewEvent::new(
            "memory.expired",
            json!({
                "memoryId": id,
                "layer": layer,
                "key": key,
                "version": version,
                "priorStatus": status,
                "reason": "sweep",
            }),
        );
        ev.swarm_id = swarm_id.clone();
        ev.task_id = task_id.clone();
        events.push(ev);
        mark_dependents_stale(tx, &id, now, events, "dependency_expired")?;
        count += 1;
    }

    // Revalidation-due: live verified+ entries whose revalidate_after_ms has passed.
    let due = {
        let mut stmt = tx
            .prepare(
                "SELECT id,status,layer,key,version,swarm_id,task_id FROM memory_entries \
                 WHERE revalidate_after_ms IS NOT NULL AND revalidate_after_ms <= ?1 \
                 AND status IN ('verified','confirmed','promoted') \
                 ORDER BY revalidate_after_ms LIMIT ?2",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![now, MAX_SWEEP_EVENTS as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                ))
            })
            .map_err(internal)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(internal)?
    };
    for (id, status, layer, key, version, swarm_id, task_id) in due {
        if count >= MAX_SWEEP_EVENTS {
            break;
        }
        tx.execute(
            "UPDATE memory_entries SET status='stale', prior_status=?, updated_by='runtime', updated_at_ms=? WHERE id=?",
            params![status, now, id],
        )
        .map_err(internal)?;
        let mut ev = NewEvent::new(
            "memory.stale",
            json!({
                "memoryId": id,
                "layer": layer,
                "key": key,
                "version": version,
                "reason": "revalidation_due",
            }),
        );
        ev.swarm_id = swarm_id.clone();
        ev.task_id = task_id.clone();
        events.push(ev);
        count += 1;
    }
    Ok(count)
}

fn deidentification_issues(
    tx: &Transaction<'_>,
    _root: &SwarmRoot,
    title: &str,
    body: &str,
) -> Result<Vec<String>, RpcError> {
    let mut issues = Vec::new();
    let haystack = format!("{} {}", title, body);

    // Project paths.
    let mut stmt = tx
        .prepare("SELECT DISTINCT project_root FROM swarms WHERE project_root IS NOT NULL AND project_root != ''")
        .map_err(internal)?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(internal)?;
    for row in rows {
        let path = row.map_err(internal)?;
        if haystack.contains(&path) {
            issues.push("project_path".into());
            break;
        }
    }

    // Secret references.
    let mut stmt = tx
        .prepare("SELECT name, variable FROM secret_refs")
        .map_err(internal)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(internal)?;
    for row in rows {
        let (name, variable) = row.map_err(internal)?;
        if haystack.contains(&name) || haystack.contains(&variable) {
            issues.push("secret_reference".into());
            break;
        }
    }

    // Member identities (names and ids).
    let mut stmt = tx
        .prepare("SELECT id, name FROM swarm_members")
        .map_err(internal)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(internal)?;
    for row in rows {
        let (id, name) = row.map_err(internal)?;
        if haystack.contains(&id) || haystack.contains(&name) {
            issues.push("member_identity".into());
            break;
        }
    }

    issues.sort();
    issues.dedup();
    Ok(issues)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use crate::store::migrations::MIGRATIONS;

    fn apply_base_migrations(conn: &mut Connection) {
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        let tx = conn.transaction().unwrap();
        for m in MIGRATIONS.iter().filter(|m| m.version < 16) {
            tx.execute_batch(m.sql).unwrap();
        }
        tx.execute_batch(MIGRATION_SQL).unwrap();
        tx.commit().unwrap();
    }

    fn temp_root() -> (SwarmRoot, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tango-memory-test-{}-{}",
            std::process::id(),
            uuid_v4()
        ));
        std::fs::create_dir_all(dir.join("objects").join("tmp")).unwrap();
        (SwarmRoot::at(&dir), dir)
    }

    fn seed_swarm(tx: &Transaction<'_>, id: &str, project_root: Option<&str>) {
        tx.execute(
            "INSERT INTO swarms(id,goal,autonomy,topology,state,budget_cny,spent_cny,max_members,max_concurrency,max_attempts,recursion_depth,project_root,base_ref,created_at_ms,updated_at_ms)
             VALUES(?1,'test goal','guarded','adaptiveHybrid','running',100,0,16,4,3,0,?2,'main',1000,1000)",
            params![id, project_root],
        )
        .unwrap();
    }

    fn seed_member(tx: &Transaction<'_>, id: &str, swarm_id: &str) {
        tx.execute(
            "INSERT INTO swarm_members(id,swarm_id,role,name,status,budget_cny,spent_cny,created_at_ms,updated_at_ms)
             VALUES(?1,?2,'worker',?1,'idle',0,0,1000,1000)",
            params![id, swarm_id],
        )
        .unwrap();
    }

    fn seed_task(tx: &Transaction<'_>, id: &str, swarm_id: &str) {
        tx.execute(
            "INSERT INTO tasks(id,swarm_id,title,description,status,priority,risk,created_at_ms,updated_at_ms)
             VALUES(?1,?2,'task','desc','pending',0,'low',1000,1000)",
            params![id, swarm_id],
        )
        .unwrap();
    }

    fn seed_object(root: &SwarmRoot, tx: &Transaction<'_>, bytes: &[u8]) -> String {
        let (digest, size) = ObjectStore::new(root).put_bytes(bytes).unwrap();
        tx.execute(
            "INSERT OR IGNORE INTO objects(digest,size,created_at_ms) VALUES(?1,?2,?3)",
            params![&digest, size as i64, 1000i64],
        )
        .unwrap();
        digest
    }

    fn capture_args(layer: &str, extra: serde_json::Map<String, Value>) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("layer".into(), json!(layer));
        map.insert("key".into(), json!("k1"));
        map.insert("title".into(), json!("title"));
        map.insert("body".into(), json!("body"));
        for (k, v) in extra {
            map.insert(k, v);
        }
        Value::Object(map)
    }

    #[test]
    fn agent_envelope_is_rejected() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, _dir) = temp_root();
        let tx = conn.transaction().unwrap();
        let err = handle(
            &tx,
            &root,
            "memory.capture",
            &json!({"memberSessionToken": "secret", "layer": "swarm", "key": "x", "title": "t", "body": "b"}),
            1000,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Forbidden);
    }

    #[test]
    fn capture_and_get_roundtrip() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, _dir) = temp_root();
        {
            let tx = conn.transaction().unwrap();
            seed_swarm(&tx, "s1", None);
            seed_member(&tx, "m1", "s1");
            seed_task(&tx, "t1", "s1");
            let args = capture_args(
                "task",
                serde_json::Map::from_iter([
                    ("swarmId".into(), json!("s1")),
                    ("taskId".into(), json!("t1")),
                    ("status".into(), json!("hypothesis")),
                    ("tags".into(), json!(["tag1"])),
                ]),
            );
            let (value, events) = handle(&tx, &root, "memory.capture", &args, 1000).unwrap();
            assert_eq!(value["status"], "hypothesis");
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].kind, "memory.captured");
            let id = value["memoryId"].as_str().unwrap();
            let (got, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": id}), 1000).unwrap();
            assert_eq!(got["layer"], "task");
            assert_eq!(got["key"], "k1");
            assert_eq!(got["status"], "hypothesis");
            assert!(got["tags"].as_array().unwrap().contains(&json!("tag1")));
            tx.commit().unwrap();
        }
    }

    #[test]
    fn capture_requires_correct_scope() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, _dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        let args = capture_args("agent", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let err = handle(&tx, &root, "memory.capture", &args, 1000).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);
    }

    #[test]
    fn verify_requires_cas_evidence() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        let args = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let (cap, _) = handle(&tx, &root, "memory.capture", &args, 1000).unwrap();
        let id = cap["memoryId"].as_str().unwrap();

        let bad = json!({"memoryId": id, "evidence": [{"kind": "code", "digest": "0".repeat(64)}]});
        assert_eq!(
            handle(&tx, &root, "memory.verify", &bad, 1000).unwrap_err().code,
            ErrorCode::Conflict
        );

        let digest = seed_object(&root, &tx, b"test evidence bytes");
        let good = json!({"memoryId": id, "evidence": [{"kind": "code", "digest": digest, "origin": "user"}]});
        let (value, _) = handle(&tx, &root, "memory.verify", &good, 1000).unwrap();
        assert_eq!(value["status"], "verified");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn confirm_requires_independent_evidence() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        let cap = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let (v, _) = handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();
        let id = v["memoryId"].as_str().unwrap();
        let d = seed_object(&root, &tx, b"evidence");
        handle(&tx, &root, "memory.verify", &json!({"memoryId": id, "evidence": [{"kind": "code", "digest": d, "origin": "user"}]}), 1000)
            .unwrap();
        let same = json!({"memoryId": id, "evidence": [{"kind": "review", "digest": d, "origin": "operator"}]});
        assert_eq!(
            handle(&tx, &root, "memory.confirm", &same, 1000).unwrap_err().code,
            ErrorCode::Conflict
        );
        let diff = json!({"memoryId": id, "evidence": [{"kind": "review", "digest": d, "origin": "reviewer"}]});
        let (value, _) = handle(&tx, &root, "memory.confirm", &diff, 1000).unwrap();
        assert_eq!(value["status"], "confirmed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn promotion_chain_and_global_deidentification() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", Some("/Users/lucas/projects/alpha"));
        seed_member(&tx, "m1", "s1");
        seed_task(&tx, "t1", "s1");

        let digest = seed_object(&root, &tx, b"artifact");
        let agent = capture_args(
            "agent",
            serde_json::Map::from_iter([
                ("swarmId".into(), json!("s1")),
                ("memberId".into(), json!("m1")),
                (
                    "body".into(),
                    json!("config lives at /Users/lucas/projects/alpha/secret.env"),
                ),
                ("evidence".into(), json!([{"kind": "code", "digest": digest, "origin": "user"}])),
            ]),
        );
        let (a, _) = handle(&tx, &root, "memory.capture", &agent, 1000).unwrap();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": a["memoryId"]}), 1000).unwrap();

        // agent -> swarm promotion is not adjacent; agent->task is.
        let bad = json!({"memoryId": a["memoryId"], "targetLayer": "swarm"});
        assert_eq!(handle(&tx, &root, "memory.promote", &bad, 1000).unwrap_err().code, ErrorCode::Conflict);

        let to_task = json!({"memoryId": a["memoryId"], "targetLayer": "task", "taskId": "t1"});
        let (t, _) = handle(&tx, &root, "memory.promote", &to_task, 1000).unwrap();
        assert_eq!(t["layer"], "task");

        let to_swarm = json!({"memoryId": t["memoryId"], "targetLayer": "swarm"});
        let (s, _) = handle(&tx, &root, "memory.promote", &to_swarm, 1000).unwrap();
        assert_eq!(s["layer"], "swarm");

        let to_project = json!({"memoryId": s["memoryId"], "targetLayer": "project"});
        let (p, _) = handle(&tx, &root, "memory.promote", &to_project, 1000).unwrap();
        assert_eq!(p["layer"], "project");

        let (promoted, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": p["memoryId"]}), 1000).unwrap();
        assert_eq!(promoted["provenance"]["sourceLayer"], "swarm");
        assert_eq!(promoted["provenance"]["sourceEntryId"], s["memoryId"]);
        assert_eq!(promoted["status"], "promoted");

        // Global promotion of text that still carries the project path is refused.
        let bad_global = json!({"memoryId": p["memoryId"], "targetLayer": "global", "deidentified": true});
        let err = handle(&tx, &root, "memory.promote", &bad_global, 1000).unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert_eq!(err.details["issues"], json!(["project_path"]));

        // Global capture without the de-identification attestation is refused.
        let no_attest = capture_args("global", serde_json::Map::from_iter([("body".into(), json!("general heuristic"))]));
        assert_eq!(
            handle(&tx, &root, "memory.capture", &no_attest, 1000).unwrap_err().code,
            ErrorCode::InvalidRequest
        );

        // Global capture with a clean body succeeds.
        let global = capture_args(
            "global",
            serde_json::Map::from_iter([
                ("deidentified".into(), json!(true)),
                ("body".into(), json!("general heuristic about file handling")),
            ]),
        );
        let (g, _) = handle(&tx, &root, "memory.capture", &global, 1000).unwrap();
        assert_eq!(g["layer"], "global");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_versions_and_dependency_cascade() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        let d = seed_object(&root, &tx, b"ev");
        let cap = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let (v1, _) = handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();
        let id1 = v1["memoryId"].as_str().unwrap();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": id1, "evidence": [{"kind": "code", "digest": d, "origin": "a"}]}), 1000).unwrap();

        let cap2 = capture_args(
            "swarm",
            serde_json::Map::from_iter([
                ("swarmId".into(), json!("s1")),
                ("key".into(), json!("k2")),
            ]),
        );
        let (v2, _) = handle(&tx, &root, "memory.capture", &cap2, 1000).unwrap();
        let id2 = v2["memoryId"].as_str().unwrap();
        // Only entries that were themselves verified go stale when a dependency dies.
        handle(&tx, &root, "memory.verify", &json!({"memoryId": id2, "evidence": [{"kind": "document", "digest": d, "origin": "a"}]}), 1000).unwrap();
        handle(&tx, &root, "memory.depend", &json!({"memoryId": id2, "dependsOnId": id1}), 1000).unwrap();

        let edit = json!({"memoryId": id1, "body": "updated body", "updatedBy": "user"});
        let (v3, _) = handle(&tx, &root, "memory.edit", &edit, 1000).unwrap();
        assert_eq!(v3["version"], 2);

        let (old, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": id1}), 1000).unwrap();
        assert_eq!(old["status"], "superseded");
        assert_eq!(old["supersededBy"], v3["memoryId"]);

        let (dep, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": id2}), 1000).unwrap();
        assert_eq!(dep["status"], "stale");
        assert_eq!(dep["priorStatus"], "verified");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dependency_cycle_rejected() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, _dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        let a = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1")), ("key".into(), json!("a"))]));
        let b = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1")), ("key".into(), json!("b"))]));
        let (va, _) = handle(&tx, &root, "memory.capture", &a, 1000).unwrap();
        let (vb, _) = handle(&tx, &root, "memory.capture", &b, 1000).unwrap();
        let ida = va["memoryId"].as_str().unwrap();
        let idb = vb["memoryId"].as_str().unwrap();
        handle(&tx, &root, "memory.depend", &json!({"memoryId": idb, "dependsOnId": ida}), 1000).unwrap();
        assert_eq!(
            handle(&tx, &root, "memory.depend", &json!({"memoryId": ida, "dependsOnId": idb}), 1000)
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
    }

    #[test]
    fn expiry_and_sweep_and_revalidate() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        {
            let tx = conn.transaction().unwrap();
            seed_swarm(&tx, "s1", None);
            let d = seed_object(&root, &tx, b"ev");
            let cap = capture_args(
                "swarm",
                serde_json::Map::from_iter([
                    ("swarmId".into(), json!("s1")),
                    ("expiresAtMs".into(), json!(1500)),
                ]),
            );
            let (v, _) = handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();
            let id = v["memoryId"].as_str().unwrap();
            handle(&tx, &root, "memory.verify", &json!({"memoryId": id, "evidence": [{"kind": "code", "digest": d, "origin": "a"}]}), 1000)
                .unwrap();
            tx.commit().unwrap();
        }
        let tx = conn.transaction().unwrap();
        let mut events = Vec::new();
        let count = sweep_due(&tx, 2000, &mut events).unwrap();
        assert_eq!(count, 1);
        assert_eq!(events[0].kind, "memory.expired");
        let id = events[0].payload["memoryId"].as_str().unwrap();
        let (entry, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": id}), 2000).unwrap();
        assert_eq!(entry["status"], "expired");

        let (rev, _) = handle(&tx, &root, "memory.revalidate", &json!({"memoryId": id}), 2000).unwrap();
        assert_eq!(rev["status"], "verified");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_isolation_and_list_requires_scope() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, _dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", Some("/p/a"));
        seed_swarm(&tx, "s2", Some("/p/b"));
        let a = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let b = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s2"))]));
        handle(&tx, &root, "memory.capture", &a, 1000).unwrap();
        handle(&tx, &root, "memory.capture", &b, 1000).unwrap();

        let (list, _) = handle(&tx, &root, "memory.list", &json!({"swarmId": "s1"}), 1000).unwrap();
        assert_eq!(list["entries"].as_array().unwrap().len(), 1);

        assert_eq!(
            handle(&tx, &root, "memory.list", &json!({}), 1000).unwrap_err().code,
            ErrorCode::InvalidRequest
        );
    }

    #[test]
    fn project_capture_from_swarm_id_stores_only_the_project_scope() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, _dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", Some("/p/alpha"));
        seed_member(&tx, "m1", "s1");
        // Deriving the project digest from `swarmId` must not leave the swarm (or any other
        // id the caller passed) on the row: the schema allows `project` rows to carry only
        // the digest.
        let args = capture_args(
            "project",
            serde_json::Map::from_iter([
                ("swarmId".into(), json!("s1")),
                ("memberId".into(), json!("m1")),
                ("taskId".into(), json!("t1")),
            ]),
        );
        let (v, _) = handle(&tx, &root, "memory.capture", &args, 1000).unwrap();
        let (got, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": v["memoryId"]}), 1000).unwrap();
        assert_eq!(got["layer"], "project");
        assert!(got["swarmId"].is_null() && got["memberId"].is_null() && got["taskId"].is_null());
        assert_eq!(got["projectDigest"], sha256_hex(b"/p/alpha"));
        let (again, _) = handle(
            &tx,
            &root,
            "memory.get",
            &json!({"layer": "project", "swarmId": "s1", "key": "k1"}),
            1000,
        )
        .unwrap();
        assert_eq!(again["memoryId"], v["memoryId"]);
    }

    #[test]
    fn context_relevance_filters_by_audience() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, _dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        seed_member(&tx, "m1", "s1");
        seed_member(&tx, "m2", "s1");
        let all = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1")), ("key".into(), json!("all"))]));
        let targeted = capture_args(
            "swarm",
            serde_json::Map::from_iter([
                ("swarmId".into(), json!("s1")),
                ("key".into(), json!("targeted")),
                ("audience".into(), json!(["m1"])),
            ]),
        );
        handle(&tx, &root, "memory.capture", &all, 1000).unwrap();
        handle(&tx, &root, "memory.capture", &targeted, 1000).unwrap();
        let (ctx1, _) = handle(&tx, &root, "memory.context", &json!({"swarmId": "s1", "memberId": "m1"}), 1000).unwrap();
        assert_eq!(ctx1["entries"].as_array().unwrap().len(), 2);
        let (ctx2, _) = handle(&tx, &root, "memory.context", &json!({"swarmId": "s1", "memberId": "m2"}), 1000).unwrap();
        assert_eq!(ctx2["entries"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn dedupe_capture_returns_existing() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, _dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        let args = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let (v1, _ev1) = handle(&tx, &root, "memory.capture", &args, 1000).unwrap();
        let (v2, ev2) = handle(&tx, &root, "memory.capture", &args, 1000).unwrap();
        assert!(v2["deduplicated"].as_bool().unwrap());
        assert_eq!(v1["memoryId"], v2["memoryId"]);
        assert!(ev2.is_empty());
    }

    #[test]
    fn delete_marks_dependents_stale() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, _dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        let a = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1")), ("key".into(), json!("a"))]));
        let b = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1")), ("key".into(), json!("b"))]));
        let (va, _) = handle(&tx, &root, "memory.capture", &a, 1000).unwrap();
        let (vb, _) = handle(&tx, &root, "memory.capture", &b, 1000).unwrap();
        let ida = va["memoryId"].as_str().unwrap();
        let idb = vb["memoryId"].as_str().unwrap();
        let d = seed_object(&root, &tx, b"supporting artifact");
        handle(&tx, &root, "memory.verify", &json!({"memoryId": idb, "evidence": [{"kind": "test", "digest": d, "origin": "ci"}]}), 1000).unwrap();
        handle(&tx, &root, "memory.depend", &json!({"memoryId": idb, "dependsOnId": ida}), 1000).unwrap();
        handle(&tx, &root, "memory.delete", &json!({"memoryId": ida}), 1000).unwrap();
        let (got, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": idb}), 1000).unwrap();
        assert_eq!(got["status"], "stale");
        assert!(
            handle(&tx, &root, "memory.get", &json!({"memoryId": ida}), 1000).is_err()
        );
    }

    #[test]
    fn routing_helpers_and_unknown_method() {
        assert!(is_memory_method("memory.capture"));
        assert!(is_read_method("memory.context") && !is_write_method("memory.context"));
        assert!(is_write_method("memory.promote") && !is_read_method("memory.promote"));
        assert!(!is_memory_method("swarm.create"));
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, _dir) = temp_root();
        let tx = conn.transaction().unwrap();
        assert_eq!(
            handle(&tx, &root, "memory.nope", &json!({}), 1000).unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn reject_and_revoke_transitions_are_guarded() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, _dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        let cap = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let (v, _) = handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();
        let id = v["memoryId"].as_str().unwrap();

        // reject keeps the row and its evidence for later inspection.
        let (r, evs) = handle(&tx, &root, "memory.reject", &json!({"memoryId": id, "reason": "not applicable"}), 1000)
            .unwrap();
        assert_eq!(r["status"], "rejected");
        assert_eq!(evs[0].kind, "memory.rejected");
        assert_eq!(
            handle(&tx, &root, "memory.revoke", &json!({"memoryId": id, "reason": "again"}), 1000)
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
        assert_eq!(
            handle(&tx, &root, "memory.verify", &json!({"memoryId": id}), 1000).unwrap_err().code,
            ErrorCode::Conflict
        );
        let (still, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": id}), 1000).unwrap();
        assert_eq!(still["status"], "rejected");
    }

    #[test]
    fn promote_requires_evidence_that_still_verifies() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", Some("/srv/project-x"));
        let digest = seed_object(&root, &tx, b"the only proof");
        let cap = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let (v, _) = handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();
        let id = v["memoryId"].as_str().unwrap();
        handle(
            &tx,
            &root,
            "memory.verify",
            &json!({"memoryId": id, "evidence": [{"kind": "test", "digest": digest, "origin": "ci"}]}),
            1000,
        )
        .unwrap();
        // Promotion works while the CAS object is intact.
        let (p, _) = handle(&tx, &root, "memory.promote", &json!({"memoryId": id, "targetLayer": "project"}), 1000)
            .unwrap();
        assert_eq!(p["layer"], "project");

        // Lose the bytes: fresh verification against the vanished object is refused,
        // and already-verified knowledge can no longer climb another layer.
        std::fs::remove_file(ObjectStore::new(&root).path_for(&digest)).unwrap();
        let cap2 = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1")), ("key".into(), json!("k2"))]));
        let (v2, _) = handle(&tx, &root, "memory.capture", &cap2, 1000).unwrap();
        let id2 = v2["memoryId"].as_str().unwrap();
        assert_eq!(
            handle(
                &tx,
                &root,
                "memory.verify",
                &json!({"memoryId": id2, "evidence": [{"kind": "test", "digest": digest, "origin": "ci"}]}),
                1000,
            )
            .unwrap_err()
            .code,
            ErrorCode::Conflict
        );
        let err = handle(
            &tx,
            &root,
            "memory.promote",
            &json!({"memoryId": p["memoryId"], "targetLayer": "global", "deidentified": true}),
            1000,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert!(err.message.contains("promotion requires verified CAS-backed evidence"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_lists_versions_and_expire_is_directed() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        let d = seed_object(&root, &tx, b"proof");
        let cap = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let (v, _) = handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();
        let id = v["memoryId"].as_str().unwrap();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": id, "evidence": [{"kind": "code", "digest": d, "origin": "a"}]}), 1000)
            .unwrap();
        handle(&tx, &root, "memory.edit", &json!({"memoryId": id, "body": "corrected"}), 2000).unwrap();

        let (h, _) = handle(&tx, &root, "memory.history", &json!({"layer": "swarm", "swarmId": "s1", "key": "k1"}), 2000)
            .unwrap();
        let entries = h["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["version"], 2);
        assert_eq!(entries[1]["status"], "superseded");

        let (e, evs) = handle(&tx, &root, "memory.expire", &json!({"memoryId": entries[0]["memoryId"]}), 3000).unwrap();
        assert_eq!(e["status"], "expired");
        assert_eq!(evs[0].kind, "memory.expired");
        // sweep must not touch already-expired rows again
        let mut sweep_events = Vec::new();
        sweep_due(&tx, 4000, &mut sweep_events).unwrap();
        assert!(sweep_events.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn revalidate_is_blocked_by_dead_dependency() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        let d = seed_object(&root, &tx, b"proof");
        let a = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1")), ("key".into(), json!("a"))]));
        let b = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1")), ("key".into(), json!("b"))]));
        let (va, _) = handle(&tx, &root, "memory.capture", &a, 1000).unwrap();
        let (vb, _) = handle(&tx, &root, "memory.capture", &b, 1000).unwrap();
        let ida = va["memoryId"].as_str().unwrap();
        let idb = vb["memoryId"].as_str().unwrap();
        for id in [ida, idb] {
            handle(&tx, &root, "memory.verify", &json!({"memoryId": id, "evidence": [{"kind": "code", "digest": d, "origin": "a"}]}), 1000)
                .unwrap();
        }
        handle(&tx, &root, "memory.depend", &json!({"memoryId": idb, "dependsOnId": ida}), 1000).unwrap();
        // Expire the dependency: the dependent goes stale, and revalidation is refused
        // until the dependency is revalidated or removed.
        handle(&tx, &root, "memory.expire", &json!({"memoryId": ida}), 2000).unwrap();
        let (dep, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": idb}), 2000).unwrap();
        assert_eq!(dep["status"], "stale");
        assert_eq!(
            handle(&tx, &root, "memory.revalidate", &json!({"memoryId": idb}), 2000).unwrap_err().code,
            ErrorCode::Conflict
        );
        handle(&tx, &root, "memory.depend", &json!({"memoryId": idb, "dependsOnId": ida, "remove": true}), 2000)
            .unwrap();
        let (back, _) = handle(&tx, &root, "memory.revalidate", &json!({"memoryId": idb}), 2000).unwrap();
        assert_eq!(back["status"], "verified");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_edit_cannot_inherit_verified_status() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        let d = seed_object(&root, &tx, b"the proof behind the first wording");
        let cap = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let (v1, _) = handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();
        let id1 = v1["memoryId"].as_str().unwrap();
        handle(
            &tx,
            &root,
            "memory.verify",
            &json!({"memoryId": id1, "evidence": [{"kind": "code", "digest": d, "origin": "ci"}]}),
            1000,
        )
        .unwrap();
        handle(
            &tx,
            &root,
            "memory.confirm",
            &json!({"memoryId": id1, "evidence": [{"kind": "review", "digest": d, "origin": "reviewer"}]}),
            1000,
        )
        .unwrap();

        // Re-wording the claim with no fresh evidence: the corrected version is a hypothesis
        // again; `confirmed` (and `verified`/`promoted`) are never inherited.
        let (v2, events) = handle(
            &tx,
            &root,
            "memory.edit",
            &json!({"memoryId": id1, "body": "corrected claim wording"}),
            2000,
        )
        .unwrap();
        assert_eq!(v2["version"], 2);
        assert_eq!(v2["status"], "hypothesis", "re-worded claim must lose its verified standing");
        assert!(v2["confidence"].as_f64().unwrap() < 0.75);
        assert_eq!(
            events.iter().find(|e| e.kind == "memory.updated").unwrap().payload["contentChanged"],
            json!(true)
        );
        let id2 = v2["memoryId"].as_str().unwrap();

        let (corrected, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": id2}), 2000).unwrap();
        assert!(corrected["evidence"].as_array().unwrap().is_empty(), "old proof must not carry over");
        assert_eq!(corrected["status"], "hypothesis");

        // The proof stays with the superseded version it was checked against.
        let (old, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": id1}), 2000).unwrap();
        assert_eq!(old["status"], "superseded");
        assert_eq!(old["evidence"].as_array().unwrap().len(), 2);
        assert_eq!(old["evidence"][0]["verified"], json!(true));

        // Without evidence of its own the new version can neither verify nor climb a layer.
        assert_eq!(
            handle(&tx, &root, "memory.verify", &json!({"memoryId": id2}), 2000).unwrap_err().code,
            ErrorCode::Conflict
        );
        let err = handle(
            &tx,
            &root,
            "memory.promote",
            &json!({"memoryId": id2, "targetLayer": "project", "projectDigest": "f".repeat(64)}),
            2000,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert!(err.message.contains("promotion requires verified"), "{err}");

        // Fresh evidence in the edit earns `verified` - and only `verified`.
        let d2 = seed_object(&root, &tx, b"proof for the corrected wording");
        let (v3, _) = handle(
            &tx,
            &root,
            "memory.edit",
            &json!({
                "memoryId": id2,
                "body": "corrected claim wording, twice checked",
                "evidence": [{"kind": "test", "digest": d2, "origin": "ci"}]
            }),
            3000,
        )
        .unwrap();
        assert_eq!(v3["status"], "verified");
        assert_eq!(v3["version"], 3);
        assert_eq!(v3["confidence"].as_f64().unwrap(), 0.75);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn metadata_only_edit_keeps_status_and_evidence() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        let d = seed_object(&root, &tx, b"unchanged claim proof");
        let cap = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let (v1, _) = handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();
        let id1 = v1["memoryId"].as_str().unwrap();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": id1, "evidence": [{"kind": "code", "digest": d}]}), 1000)
            .unwrap();

        let (v2, events) = handle(
            &tx,
            &root,
            "memory.edit",
            &json!({"memoryId": id1, "tags": ["reindexed"], "kind": "interface_change"}),
            2000,
        )
        .unwrap();
        assert_eq!(v2["version"], 2);
        assert_eq!(v2["status"], "verified", "the claim itself did not change");
        assert_eq!(
            events.iter().find(|e| e.kind == "memory.updated").unwrap().payload["contentChanged"],
            json!(false)
        );
        let (got, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": v2["memoryId"]}), 2000).unwrap();
        assert_eq!(got["evidence"].as_array().unwrap().len(), 1);
        assert_eq!(got["evidence"][0]["verified"], json!(true));
        assert!(got["tags"].as_array().unwrap().contains(&json!("reindexed")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn global_edit_cannot_bypass_deidentification() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", Some("/srv/acme-billing"));
        seed_member(&tx, "m1", "s1");
        tx.execute(
            "INSERT INTO secret_refs(id,name,source,variable,swarm_id,created_at_ms,allowed_hosts_json,inject_header,inject_format) \
             VALUES('sec-1','ACME_DB_PASSWORD','environment','ACME_DB_PASSWORD','s1',1000,'[]','Authorization','Bearer {value}')",
            [],
        )
        .unwrap();
        let d = seed_object(&root, &tx, b"clean global proof");
        let cap = capture_args(
            "global",
            serde_json::Map::from_iter([
                ("deidentified".into(), json!(true)),
                ("body".into(), json!("general heuristic about file handling")),
            ]),
        );
        let (v, _) = handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();
        let id = v["memoryId"].as_str().unwrap();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": id, "evidence": [{"kind": "document", "digest": d}]}), 1000)
            .unwrap();

        for (field, value, expected, probe) in [
            ("body", "general heuristic; the schema lives under /srv/acme-billing", json!(["project_path"]), "acme-billing"),
            ("body", "rotate ACME_DB_PASSWORD before reuse", json!(["secret_reference"]), "ACME_DB_PASSWORD"),
            ("title", "learned from m1 while debugging", json!(["member_identity"]), "while debugging"),
        ] {
            let args = json!({"memoryId": id, field: value});
            let err = handle(&tx, &root, "memory.edit", &args, 2000).unwrap_err();
            assert_eq!(err.code, ErrorCode::Conflict, "global edit through {field} must be screened");
            assert_eq!(err.details["issues"], expected, "{field} edit issues");
            // The rejected content is never echoed back into the error.
            let rendered = format!("{err:?}");
            assert!(!rendered.contains(probe), "error echoed the rejected content: {rendered}");
        }

        // Nothing was written by the refused edits, and a clean edit still goes through.
        let (entry, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": id}), 2000).unwrap();
        assert_eq!(entry["version"], 1);
        assert_eq!(entry["body"], "general heuristic about file handling");
        assert_eq!(entry["status"], "verified");
        let (v2, _) = handle(
            &tx,
            &root,
            "memory.edit",
            &json!({"memoryId": id, "tags": ["general"]}),
            2500,
        )
        .unwrap();
        assert_eq!(v2["version"], 2);
        assert_eq!(v2["status"], "verified");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_rejects_different_body_for_a_live_key() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        let d = seed_object(&root, &tx, b"proof");
        let cap = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let (v1, _) = handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();
        let id1 = v1["memoryId"].as_str().unwrap();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": id1, "evidence": [{"kind": "code", "digest": d}]}), 1000)
            .unwrap();

        let rewrite = capture_args(
            "swarm",
            serde_json::Map::from_iter([
                ("swarmId".into(), json!("s1")),
                ("body".into(), json!("a different claim under the same key")),
            ]),
        );
        let err = handle(&tx, &root, "memory.capture", &rewrite, 2000).unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert!(err.message.contains("use memory.edit"), "{err}");

        // Exactly one live row per (scope, key): the verified entry is still what the scope stands behind.
        let (live, _) = handle(
            &tx,
            &root,
            "memory.get",
            &json!({"layer": "swarm", "swarmId": "s1", "key": "k1"}),
            2000,
        )
        .unwrap();
        assert_eq!(live["memoryId"], id1);
        assert_eq!(live["status"], "verified");
        let (list, _) = handle(&tx, &root, "memory.list", &json!({"swarmId": "s1"}), 2000).unwrap();
        assert_eq!(list["total"].as_i64().unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn revoke_reaches_the_promoted_copy() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", Some("/p/alpha"));
        let d = seed_object(&root, &tx, b"proof");
        let cap = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let (v, _) = handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();
        let id = v["memoryId"].as_str().unwrap();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": id, "evidence": [{"kind": "code", "digest": d}]}), 1000)
            .unwrap();
        let (p, _) = handle(
            &tx,
            &root,
            "memory.promote",
            &json!({"memoryId": id, "targetLayer": "project"}),
            1000,
        )
        .unwrap();
        let copy = p["memoryId"].as_str().unwrap().to_string();

        let (_, events) = handle(&tx, &root, "memory.revoke", &json!({"memoryId": id, "reason": "withdrawn"}), 2000)
            .unwrap();
        let stale = events
            .iter()
            .find(|e| e.kind == "memory.stale")
            .expect("revoking the source must invalidate the copy it was promoted into");
        assert_eq!(stale.payload["memoryId"], copy);
        assert_eq!(stale.payload["dueTo"], id);

        let (got, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": &copy}), 2000).unwrap();
        assert_eq!(got["status"], "stale");
        assert_eq!(got["priorStatus"], "promoted");
        // The copy may not restore itself while its source stays revoked.
        assert_eq!(
            handle(&tx, &root, "memory.revalidate", &json!({"memoryId": &copy}), 2000).unwrap_err().code,
            ErrorCode::Conflict
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_needs_the_owning_scope_not_just_a_layer() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, _dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", Some("/p/alpha"));
        seed_member(&tx, "m1", "s1");
        let cap = capture_args(
            "agent",
            serde_json::Map::from_iter([
                ("swarmId".into(), json!("s1")),
                ("memberId".into(), json!("m1")),
            ]),
        );
        handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();

        for args in [json!({"layer": "agent"}), json!({"layer": "task"}), json!({"layer": "swarm"}), json!({"layer": "project"})] {
            assert_eq!(
                handle(&tx, &root, "memory.list", &args, 1000).unwrap_err().code,
                ErrorCode::InvalidRequest,
                "layer {args} must not dump every tenant's memory"
            );
        }
        let (scoped, _) = handle(
            &tx,
            &root,
            "memory.list",
            &json!({"layer": "agent", "swarmId": "s1", "memberId": "m1"}),
            1000,
        )
        .unwrap();
        assert_eq!(scoped["total"].as_i64().unwrap(), 1);
        let (global, _) = handle(&tx, &root, "memory.list", &json!({"layer": "global"}), 1000).unwrap();
        assert_eq!(global["total"].as_i64().unwrap(), 0);
    }

    #[test]
    fn revalidate_refuses_a_dependency_that_lost_its_proof() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", None);
        let d = seed_object(&root, &tx, b"shared proof");
        let a = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1")), ("key".into(), json!("a"))]));
        let b = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1")), ("key".into(), json!("b"))]));
        let (va, _) = handle(&tx, &root, "memory.capture", &a, 1000).unwrap();
        let (vb, _) = handle(&tx, &root, "memory.capture", &b, 1000).unwrap();
        let ida = va["memoryId"].as_str().unwrap();
        let idb = vb["memoryId"].as_str().unwrap().to_string();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": ida, "evidence": [{"kind": "code", "digest": d}]}), 1000).unwrap();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": &idb, "evidence": [{"kind": "document", "digest": d}]}), 1000).unwrap();
        handle(&tx, &root, "memory.depend", &json!({"memoryId": &idb, "dependsOnId": ida}), 1000).unwrap();

        // Correcting the dependency re-opens the dependent, and the dependency edge follows
        // the corrected version instead of dead-ending on the superseded row.
        let (va2, events) = handle(
            &tx,
            &root,
            "memory.edit",
            &json!({"memoryId": ida, "body": "the dependency changed its claim"}),
            2000,
        )
        .unwrap();
        assert_eq!(va2["status"], "hypothesis");
        let ida2 = va2["memoryId"].as_str().unwrap().to_string();
        assert!(events.iter().any(|e| e.kind == "memory.stale" && e.payload["memoryId"] == idb.as_str()));
        let (dep, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": &idb}), 2000).unwrap();
        assert_eq!(dep["status"], "stale");
        assert!(dep["dependencies"].as_array().unwrap().iter().any(|x| x["memoryId"] == ida2));

        // A hypothesis cannot carry a verified claim.
        assert_eq!(
            handle(&tx, &root, "memory.revalidate", &json!({"memoryId": &idb}), 2000).unwrap_err().code,
            ErrorCode::Conflict
        );
        // Once the corrected dependency verifies again, the dependent restores.
        handle(&tx, &root, "memory.verify", &json!({"memoryId": &ida2, "evidence": [{"kind": "code", "digest": d}]}), 3000).unwrap();
        let (back, _) = handle(&tx, &root, "memory.revalidate", &json!({"memoryId": &idb}), 3000).unwrap();
        assert_eq!(back["status"], "verified");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn revalidating_a_live_promoted_copy_keeps_its_layer() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", Some("/p/alpha"));
        let d = seed_object(&root, &tx, b"proof");
        let cap = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let (v, _) = handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();
        let id = v["memoryId"].as_str().unwrap();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": id, "evidence": [{"kind": "code", "digest": d}]}), 1000).unwrap();
        let (p, _) = handle(&tx, &root, "memory.promote", &json!({"memoryId": id, "targetLayer": "project"}), 1000).unwrap();
        let copy = p["memoryId"].as_str().unwrap().to_string();

        // A periodic revalidation of a live promoted copy must not drop it back a layer.
        let (again, _) = handle(&tx, &root, "memory.revalidate", &json!({"memoryId": &copy}), 2000).unwrap();
        assert_eq!(again["status"], "promoted");
        let (got, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": &copy}), 2000).unwrap();
        assert_eq!(got["revalidationCount"].as_i64().unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn promotion_that_replaces_a_target_invalidates_its_dependents() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", Some("/p/alpha"));
        let d1 = seed_object(&root, &tx, b"first proof");
        let d2 = seed_object(&root, &tx, b"second proof");
        let cap = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let (v, _) = handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();
        let id = v["memoryId"].as_str().unwrap();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": id, "evidence": [{"kind": "code", "digest": d1}]}), 1000).unwrap();
        let (p1, _) = handle(&tx, &root, "memory.promote", &json!({"memoryId": id, "targetLayer": "project"}), 1000).unwrap();
        let copy = p1["memoryId"].as_str().unwrap().to_string();

        let b = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1")), ("key".into(), json!("b"))]));
        let (vb, _) = handle(&tx, &root, "memory.capture", &b, 1000).unwrap();
        let idb = vb["memoryId"].as_str().unwrap().to_string();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": &idb, "evidence": [{"kind": "document", "digest": d1}]}), 1000).unwrap();
        handle(&tx, &root, "memory.depend", &json!({"memoryId": &idb, "dependsOnId": &copy}), 1000).unwrap();

        // A different claim promoted under the same project key replaces the live copy.
        let other = capture_args(
            "swarm",
            serde_json::Map::from_iter([
                ("swarmId".into(), json!("s1")),
                ("key".into(), json!("k2")),
                ("body".into(), json!("a different project-level claim")),
            ]),
        );
        let (v2, _) = handle(&tx, &root, "memory.capture", &other, 2000).unwrap();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": v2["memoryId"], "evidence": [{"kind": "test", "digest": d2}]}), 2000).unwrap();
        let (p2, events) = handle(
            &tx,
            &root,
            "memory.promote",
            &json!({"memoryId": v2["memoryId"], "targetLayer": "project", "targetKey": "k1"}),
            3000,
        )
        .unwrap();
        assert_ne!(p2["memoryId"], copy);
        assert!(
            events.iter().any(|e| e.kind == "memory.stale" && e.payload["memoryId"] == idb),
            "{events:?}"
        );
        let (old_copy, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": &copy}), 3000).unwrap();
        assert_eq!(old_copy["status"], "superseded");
        let (dep, _) = handle(&tx, &root, "memory.get", &json!({"memoryId": &idb}), 3000).unwrap();
        assert_eq!(dep["status"], "stale");
        assert_eq!(dep["priorStatus"], "verified");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_edit_cascades_through_the_promoted_copy() {
        // Correcting the source entry re-opens everything that was built on the copy it
        // was promoted into, not just the entry the caller passed.
        let mut conn = Connection::open_in_memory().unwrap();
        apply_base_migrations(&mut conn);
        let (root, dir) = temp_root();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s1", Some("/p/alpha"));
        let d = seed_object(&root, &tx, b"proof");
        let cap = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1"))]));
        let (v, _) = handle(&tx, &root, "memory.capture", &cap, 1000).unwrap();
        let id = v["memoryId"].as_str().unwrap();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": id, "evidence": [{"kind": "code", "digest": d}]}), 1000).unwrap();
        let (p, _) = handle(&tx, &root, "memory.promote", &json!({"memoryId": id, "targetLayer": "project"}), 1000).unwrap();
        let copy = p["memoryId"].as_str().unwrap().to_string();
        let b = capture_args("swarm", serde_json::Map::from_iter([("swarmId".into(), json!("s1")), ("key".into(), json!("b"))]));
        let (vb, _) = handle(&tx, &root, "memory.capture", &b, 1000).unwrap();
        let idb = vb["memoryId"].as_str().unwrap().to_string();
        handle(&tx, &root, "memory.verify", &json!({"memoryId": &idb, "evidence": [{"kind": "document", "digest": d}]}), 1000).unwrap();
        handle(&tx, &root, "memory.depend", &json!({"memoryId": &idb, "dependsOnId": &copy}), 1000).unwrap();

        let (_, events) = handle(
            &tx,
            &root,
            "memory.edit",
            &json!({"memoryId": id, "body": "the claim was wrong and got corrected"}),
            2000,
        )
        .unwrap();
        let stale_ids: Vec<&str> = events
            .iter()
            .filter(|e| e.kind == "memory.stale")
            .map(|e| e.payload["memoryId"].as_str().unwrap())
            .collect();
        assert!(stale_ids.contains(&copy.as_str()), "promoted copy: {stale_ids:?}");
        assert!(stale_ids.contains(&idb.as_str()), "dependent of the copy: {stale_ids:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
