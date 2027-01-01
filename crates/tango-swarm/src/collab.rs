//! Phase 1 M1 collaboration domain: swarms, members, task graph, automatic
//! dispatch, leases/fencing, deliverables, quality gates, messages, acceptance
//! tracking, handoffs and the Action Ledger. All mutations run inside the
//! Engine's `BEGIN IMMEDIATE` transaction with their events.

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};

use crate::events::{Actor, NewEvent};
use crate::protocol::{ErrorCode, RpcError};
use crate::store::{Store, StoreError};
use crate::util::uuid_v4;

pub(crate) mod direct;
mod discussion;
mod human;
mod interrupt;

const DEFAULT_LEASE_TTL_MS: i64 = 30_000;
const MAX_RECURSION_DEPTH: i64 = 3;

/// Runtime quota ceilings for the 039 local resource ledger. Kept in
/// `runtime_meta` like `global_max_concurrency` so every scheduling
/// transaction reads the same live values; 0 means unlimited.
pub const LOCAL_RESOURCE_KEYS: [(&str, &str); 3] = [
    ("local_cpu_quota", "cpuCores"),
    ("local_memory_mb_quota", "memoryMb"),
    ("local_gpu_quota", "gpuCount"),
];

/// One local resource dimension of the 039 unified resource ledger: a
/// runtime-wide quota ceiling plus the amount reserved by currently active
/// leases. `quota == 0` means unlimited; a task demand of 0 never consumes
/// quota, and a quota of 0 never blocks a dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceDimension {
    pub meta_key: &'static str,
    pub quota: i64,
    pub reserved: i64,
}

impl ResourceDimension {
    /// True when holding `held` reserved units (including a new demand of
    /// `requested`) stays within the quota ceiling.
    pub fn fits(&self, requested: i64) -> bool {
        self.quota <= 0 || self.reserved.saturating_add(requested) <= self.quota
    }

    /// Free units under the ceiling; unlimited quotas report `i64::MAX`.
    pub fn available(&self) -> i64 {
        if self.quota <= 0 {
            return i64::MAX;
        }
        (self.quota - self.reserved).max(0)
    }
}

fn meta_i64(conn: &Connection, key: &str) -> Result<i64, RpcError> {
    let row: Option<i64> = conn
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM runtime_meta WHERE key=?1",
            params![key],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(internal)?;
    Ok(row.unwrap_or(0))
}

/// Reads every local resource quota and what the currently active local
/// leases reserve (active leases only: expired/released leases do not hold
/// quota, so recovery is automatic as leases end).
fn local_resource_dimensions(
    conn: &Connection,
) -> Result<Vec<(&'static str, ResourceDimension)>, RpcError> {
    let reserved: (i64, i64, i64) = conn
        .query_row(
            "SELECT COALESCE(SUM(t.cpu),0),COALESCE(SUM(t.memory_mb),0),COALESCE(SUM(t.gpu),0) \
             FROM task_leases l JOIN tasks t ON t.id=l.task_id WHERE l.status='active' \
             AND NOT EXISTS (SELECT 1 FROM remote_reservations r WHERE r.lease_id=l.lease_id)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(internal)?;
    let reserved = [reserved.0, reserved.1, reserved.2];
    let mut out = Vec::new();
    for (key, _) in LOCAL_RESOURCE_KEYS {
        let quota = meta_i64(conn, key)?;
        let index = match key {
            "local_cpu_quota" => 0,
            "local_memory_mb_quota" => 1,
            _ => 2,
        };
        out.push((
            key,
            ResourceDimension {
                meta_key: key,
                quota,
                reserved: reserved[index],
            },
        ));
    }
    Ok(out)
}

pub fn is_read_method(method: &str) -> bool {
    matches!(
        method,
        "swarm.get"
            | "swarm.list"
            | "swarm.finishPreview"
            | "swarm.goalHistory"
            | "swarm.define"
            | "resource.status"
            | "resource.quotas"
            | "task.list"
            | "task.get"
            | "message.list"
            | "action.list"
            | "handoff.list"
            | "coordinator.status"
            | "approval.list"
            | "budget.status"
            | "cost.attribution"
            | "resource.cleanupCheck"
            | "audit.query"
            | "audit.export"
            | "deliverable.list"
            | "worker.assignment"
            | "worker.list"
            | "sandbox.status"
            | "worker.reviewAssignment"
            | "secret.list"
            | "template.list"
            | "template.get"
            | "template.export"
            | "archive.list"
            | "archive.get"
            | "archive.export"
            | "team.list"
            | "team.get"
            | "proposal.list"
            | "dispute.list"
            | "dispute.get"
            | "delegation.list"
            | "delegation.lineage"
            | "retro.list"
            | "retro.get"
            | "retro.export"
            | "team.profile"
            | "team.profile.diff"
            | "member.grants"
            | "member.session.list"
    )
}

pub fn is_write_method(method: &str) -> bool {
    matches!(
        method,
        "swarm.create"
            | "swarm.pause"
            | "swarm.resume"
            | "swarm.cancel"
            | "swarm.setBudget"
            | "swarm.setConcurrency"
            | "swarm.setMaxAttempts"
            | "swarm.setCostAlert"
            | "swarm.launchWorkers"
            | "resource.setConcurrency"
            | "resource.setQuota"
            | "swarm.setGoal"
            | "delegation.decide"
            | "archive.prune"
            | "archive.restore"
            | "template.import"
            | "team.promote"
            | "team.apply"
            | "team.delete"
            | "team.profile.pin"
            | "team.profile.unpin"
            | "team.profile.applySuggestion"
            | "team.profile.rollback"
            | "team.profile.auto"
            | "swarm.plan"
            | "member.add"
            | "member.attach"
            | "member.session.create"
            | "member.session.revoke"
            | "agent.call"
            | "member.setStatus"
            | "member.grant"
            | "member.revoke"
            | "task.create"
            | "task.setBudget"
            | "task.setMaxAttempts"
            | "task.retry"
            | "task.pause"
            | "task.resume"
            | "task.humanTakeover"
            | "task.handback"
            | "task.dispatch"
            | "task.progress"
            | "task.complete"
            | "task.fail"
            | "task.update"
            | "task.infrastructureFailure"
            | "task.review"
            | "task.release"
            | "task.takeover"
            | "lease.renew"
            | "lease.pauseAck"
            | "worker.writerBegin"
            | "worker.writerCheck"
            | "worker.writerEnd"
            | "member.heartbeat"
            | "deliverable.add"
            | "acceptance.evaluate"
            | "message.direct"
            | "message.discuss"
            | "message.send"
            | "message.deliver"
            | "message.ack"
            | "message.expire"
            | "proposal.create"
            | "proposal.decide"
            | "dispute.open"
            | "dispute.addEvidence"
            | "dispute.negotiate"
            | "dispute.decide"
            | "action.begin"
            | "action.update"
            | "handoff.create"
            | "handoff.acknowledge"
            | "approval.request"
            | "approval.decide"
            | "cost.record"
            | "secret.register"
            | "secret.revoke"
            | "broker.request"
            | "model.request"
    )
}

fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::invalid_request(message)
}

fn conflict(message: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::Conflict, message)
}

fn not_found(message: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::NotFound, message)
}

fn internal(error: impl std::fmt::Display) -> RpcError {
    RpcError::new(
        ErrorCode::Internal,
        format!("collaboration query failed: {error}"),
    )
}

fn obj(params: &Value) -> Result<&serde_json::Map<String, Value>, RpcError> {
    params
        .as_object()
        .ok_or_else(|| invalid("params must be an object"))
}

fn req_str<'a>(object: &'a serde_json::Map<String, Value>, key: &str) -> Result<&'a str, RpcError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid(format!("{key} must be a non-empty string")))
}

fn opt_str<'a>(object: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn string_list(value: Option<&Value>, key: &str) -> Result<Vec<String>, RpcError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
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

fn opt_i64(
    object: &serde_json::Map<String, Value>,
    key: &str,
    default: i64,
) -> Result<i64, RpcError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_i64()
            .ok_or_else(|| invalid(format!("{key} must be an integer"))),
    }
}

fn opt_f64(
    object: &serde_json::Map<String, Value>,
    key: &str,
    default: f64,
) -> Result<f64, RpcError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or_else(|| invalid(format!("{key} must be a non-negative number"))),
    }
}

fn json_array(list: &[String]) -> String {
    serde_json::to_string(list).unwrap_or_else(|_| "[]".to_string())
}

fn parse_json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

/// A criterion may explicitly reserve final confirmation for the user (for example a scope,
/// risk-acceptance or business sign-off criterion). Accept the common spellings so criteria
/// created through declarative files, previews and goal updates keep the same protection.
fn criterion_requires_user_confirmation(criterion: &Value) -> bool {
    let Some(object) = criterion.as_object() else {
        return false;
    };
    for key in [
        "requiresUserConfirmation",
        "userConfirmationRequired",
        "userConfirmation",
        "requiresUserConfirm",
        "needsUserConfirmation",
        "requiresUserApproval",
        "userApprovalRequired",
        "humanConfirmationRequired",
        "requiresUser",
        "confirmationRequired",
    ] {
        if object.get(key).and_then(Value::as_bool) == Some(true) {
            return true;
        }
    }
    for key in [
        "confirmation",
        "confirmedBy",
        "verifier",
        "verificationMethod",
        "evidenceSource",
        "evidenceType",
    ] {
        if let Some(value) = object.get(key) {
            let texts: Vec<String> = match value {
                Value::String(s) => vec![s.clone()],
                Value::Object(map) => map
                    .values()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                _ => Vec::new(),
            };
            for text in texts {
                let lower = text.to_lowercase();
                let compact = lower.replace([' ', '-', '_'], "");
                if compact == "user"
                    || compact.contains("用户确认")
                    || compact.contains("confirmedbyuser")
                    || (compact.contains("user")
                        && (compact.contains("confirm")
                            || compact.contains("approv")
                            || compact.contains("signoff")))
                {
                    return true;
                }
            }
        }
    }
    false
}

fn json_value_is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
        _ => false,
    }
}

fn evidence_is_empty(evidence: &Value) -> bool {
    match evidence {
        Value::Object(map) => !map.values().any(|value| !json_value_is_empty(value)),
        _ => true,
    }
}

fn evidence_ref<'a>(evidence: &'a Value, keys: &[&str]) -> Option<&'a str> {
    let object = evidence.as_object()?;
    for key in keys {
        if let Some(value) = object.get(*key).and_then(Value::as_str) {
            if !value.trim().is_empty() {
                return Some(value);
            }
        }
    }
    None
}

/// Effective ceiling for a delegated child: inherited from the parent's own delegation row when
/// it is itself a child, otherwise from the union of its current members' grants. An empty list
/// means "not narrowed" (matching the rest of the collaboration model, where empty grants do not
/// restrict access).
fn parent_delegation_ceiling(
    tx: &Transaction<'_>,
    parent_id: &str,
) -> Result<(Vec<String>, Vec<String>, Vec<String>), RpcError> {
    let inherited: Option<(String, String, String)> = tx
        .query_row(
            "SELECT allowed_capabilities_json,allowed_dirs_json,allowed_tools_json \
             FROM delegations WHERE child_swarm_id=?1",
            params![parent_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(internal)?;
    if let Some((caps, dirs, tools)) = inherited {
        return Ok((
            serde_json::from_str(&caps).unwrap_or_default(),
            serde_json::from_str(&dirs).unwrap_or_default(),
            serde_json::from_str(&tools).unwrap_or_default(),
        ));
    }
    let mut caps = Vec::new();
    let mut dirs = Vec::new();
    let mut tools = Vec::new();
    let mut stmt = tx
        .prepare(
            "SELECT capabilities_json,allowed_dirs_json,allowed_tools_json \
             FROM swarm_members WHERE swarm_id=?1",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![parent_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    for (c, d, t) in rows {
        for item in serde_json::from_str::<Vec<String>>(&c).unwrap_or_default() {
            if !caps.contains(&item) {
                caps.push(item);
            }
        }
        for item in serde_json::from_str::<Vec<String>>(&d).unwrap_or_default() {
            if !dirs.contains(&item) {
                dirs.push(item);
            }
        }
        for item in serde_json::from_str::<Vec<String>>(&t).unwrap_or_default() {
            if !tools.contains(&item) {
                tools.push(item);
            }
        }
    }
    Ok((caps, dirs, tools))
}

/// Requested values must be a subset of the inherited ceiling; omitting them inherits the
/// ceiling unchanged. An empty ceiling dimension is unrestricted.
fn narrow_to_ceiling(
    requested: Vec<String>,
    ceiling: &[String],
    field: &str,
) -> Result<Vec<String>, RpcError> {
    if ceiling.is_empty() {
        return Ok(requested);
    }
    if requested.is_empty() {
        return Ok(ceiling.to_vec());
    }
    for item in &requested {
        if !ceiling.iter().any(|allowed| allowed == item) {
            return Err(conflict(format!(
                "{field} {item:?} exceeds parent delegation ceiling"
            )));
        }
    }
    Ok(requested)
}

fn validate_child_grants(
    tx: &Transaction<'_>,
    swarm_id: &str,
    caps: &[String],
    dirs: &[String],
    tools: &[String],
) -> Result<(), RpcError> {
    let row: Option<(String, String, String)> = tx
        .query_row(
            "SELECT allowed_capabilities_json,allowed_dirs_json,allowed_tools_json \
             FROM delegations WHERE child_swarm_id=?1",
            params![swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((c, d, t)) = row else {
        return Ok(());
    };
    for (values, json_text, field) in [
        (caps, c, "capability"),
        (dirs, d, "allowedDir"),
        (tools, t, "allowedTool"),
    ] {
        let ceiling: Vec<String> = serde_json::from_str(&json_text).unwrap_or_default();
        if ceiling.is_empty() {
            continue;
        }
        for value in values {
            if !ceiling.iter().any(|allowed| allowed == value) {
                return Err(conflict(format!(
                    "child cannot expand beyond parent delegation: {field} {value:?}"
                )));
            }
        }
    }
    Ok(())
}

fn max_recursion_depth(tx: &Transaction<'_>) -> i64 {
    tx.query_row(
        "SELECT CAST(value AS INTEGER) FROM runtime_meta WHERE key='max_recursion_depth'",
        [],
        |r| r.get(0),
    )
    .optional()
    .ok()
    .flatten()
    .unwrap_or(MAX_RECURSION_DEPTH)
}

fn has_non_running_ancestor(tx: &Transaction<'_>, swarm_id: &str) -> Result<bool, RpcError> {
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

/// Why this swarm's lineage cannot do new work or accrue charges: its own or an ancestor's
/// delegation is closed (rejected/cancelled/expired/returned) or its deadline has elapsed.
fn delegation_block_reason(
    tx: &Transaction<'_>,
    swarm_id: &str,
    now_ms: i64,
) -> Result<Option<String>, RpcError> {
    let row: Option<(String, String, Option<i64>)> = tx
        .query_row(
            "WITH RECURSIVE lineage(id,depth) AS ( \
               SELECT ?1,0 \
               UNION ALL \
               SELECT s.parent_swarm_id,l.depth+1 FROM swarms s JOIN lineage l ON s.id=l.id \
               WHERE s.parent_swarm_id IS NOT NULL) \
             SELECT d.id,d.status,d.deadline_at_ms FROM delegations d \
             JOIN lineage l ON d.child_swarm_id=l.id \
             WHERE d.status NOT IN ('active','rework') \
                OR (d.deadline_at_ms IS NOT NULL AND d.deadline_at_ms <= ?2) \
             ORDER BY l.depth ASC, d.created_at_ms ASC LIMIT 1",
            params![swarm_id, now_ms],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(internal)?;
    Ok(row.map(|(_id, status, _deadline)| {
        if matches!(status.as_str(), "active" | "rework") {
            "delegation deadline has elapsed".to_string()
        } else {
            format!("delegation is {status}; delegated subtree cannot continue")
        }
    }))
}

/// All descendant swarm ids of `swarm_id` (excluding itself), parents before children.
fn descendant_swarm_ids(tx: &Transaction<'_>, swarm_id: &str) -> Result<Vec<String>, RpcError> {
    let mut stmt = tx
        .prepare(
            "WITH RECURSIVE tree(id,depth) AS ( \
               SELECT id,1 FROM swarms WHERE parent_swarm_id=?1 \
               UNION ALL \
               SELECT s.id,t.depth+1 FROM swarms s JOIN tree t ON s.parent_swarm_id=t.id) \
             SELECT id FROM tree ORDER BY depth ASC, id ASC",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![swarm_id], |r| r.get::<_, String>(0))
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    Ok(rows)
}

fn tx_err(error: rusqlite::Error) -> RpcError {
    internal(error)
}

/// Executes one write method inside the Engine transaction.
use crate::config::RiskPolicy;

pub fn handle(
    tx: &Transaction<'_>,
    root: &crate::paths::SwarmRoot,
    method: &str,
    params: &Value,
    now_ms: i64,
    policy: &RiskPolicy,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    match method {
        "swarm.create" => create_swarm(tx, root, params, now_ms),
        "swarm.plan" => plan_swarm(tx, root, params, now_ms),
        "swarm.setGoal" => set_goal(tx, params, now_ms),
        "delegation.decide" => decide_delegation(tx, params, now_ms),
        "archive.prune" => prune_archive(tx, root, params, now_ms),
        "archive.restore" => restore_archive_cmd(tx, root, params, now_ms),
        "template.import" => import_template_cmd(params, root, now_ms),
        "team.promote" => promote_team_cmd(tx, root, params, now_ms),
        "team.apply" => apply_team_cmd(tx, root, params, now_ms),
        "team.delete" => delete_team_cmd(tx, root, params, now_ms),
        "team.profile.pin" => profile_write(root, params, now_ms, crate::profiles::pin_profile),
        "team.profile.unpin" => profile_write(root, params, now_ms, crate::profiles::unpin_profile),
        "team.profile.applySuggestion" => {
            profile_write(root, params, now_ms, crate::profiles::apply_suggestion)
        }
        "team.profile.rollback" => {
            profile_write(root, params, now_ms, crate::profiles::rollback_profile)
        }
        "team.profile.auto" => {
            profile_write(root, params, now_ms, crate::profiles::set_auto_optimize)
        }
        "swarm.pause" => pause_swarm(tx, params, now_ms),
        "swarm.resume" => resume_swarm(tx, params, now_ms),
        "swarm.cancel" => cancel_swarm(tx, params, now_ms),
        "swarm.setBudget" => set_budget(tx, params, now_ms),
        "swarm.setConcurrency" => set_swarm_concurrency(tx, params, now_ms),
        "swarm.setMaxAttempts" => set_swarm_max_attempts(tx, params, now_ms),
        "swarm.setCostAlert" => set_cost_alert(tx, params, now_ms),
        "resource.setConcurrency" => set_global_concurrency(tx, params, now_ms),
        "resource.setQuota" => set_local_quota(tx, params, now_ms),
        "member.add" => add_member(tx, params, now_ms),
        "member.attach" => attach_member(tx, params, now_ms),
        "member.session.create" => create_member_session(tx, params, now_ms),
        "member.session.revoke" => revoke_member_session(tx, params, now_ms),
        "agent.call" => agent_call(tx, params, now_ms),
        "member.grant" => grant_member(tx, params, now_ms, true),
        "member.revoke" => grant_member(tx, params, now_ms, false),
        "member.setStatus" => set_member_status(tx, params, now_ms),
        "task.create" => create_task(tx, params, now_ms),
        "task.setBudget" => set_task_budget(tx, params, now_ms),
        "task.setMaxAttempts" => set_task_max_attempts(tx, params, now_ms),
        "task.retry" => retry_task(tx, params, now_ms),
        "task.pause" | "task.resume" => interrupt::control(tx, params, now_ms, method == "task.resume"),
        "task.humanTakeover" | "task.handback" => human::control(tx, root, params, now_ms, method == "task.handback"),
        "task.dispatch" => dispatch(tx, params, now_ms),
        "task.progress" => task_progress(tx, params, now_ms),
        "task.complete" => complete_task(tx, params, now_ms),
        "task.fail" => fail_task(tx, params, now_ms),
        "task.update" => update_task(tx, params, now_ms),
        "task.infrastructureFailure" => infrastructure_failure(tx, params, now_ms),
        "task.review" => review_task(tx, params, now_ms),
        "task.release" => release_task(tx, params, now_ms),
        "task.takeover" => takeover_task(tx, params, now_ms),
        "lease.renew" => renew_lease(tx, params, now_ms),
        "lease.pauseAck" => pause_ack(tx, params, now_ms),
        "worker.writerBegin" => writer_begin(tx, params, now_ms),
        "worker.writerCheck" => writer_check(tx, params, now_ms),
        "worker.writerEnd" => writer_end(tx, params, now_ms),
        "member.heartbeat" => heartbeat(tx, params, now_ms),
        "deliverable.add" => add_deliverable(tx, params, now_ms),
        "acceptance.evaluate" => evaluate_acceptance(tx, params, now_ms, false),
        "message.direct" => direct::queue(tx, params, now_ms),
        "message.discuss" => discussion::post(tx, params, now_ms),
        "message.send" => send_message(tx, params, now_ms),
        "message.deliver" => deliver_message(tx, params, now_ms),
        "message.ack" => ack_message(tx, params, now_ms),
        "message.expire" => expire_message(tx, params, now_ms),
        "proposal.create" => create_proposal(tx, params, now_ms),
        "proposal.decide" => decide_proposal(tx, params, now_ms),
        "dispute.open" => open_dispute(tx, params, now_ms),
        "dispute.addEvidence" => add_dispute_evidence(tx, params, now_ms),
        "dispute.negotiate" => negotiate_dispute(tx, params, now_ms),
        "dispute.decide" => decide_dispute(tx, params, now_ms),
        "action.begin" => begin_action(tx, params, now_ms, policy),
        "action.update" => update_action(tx, params, now_ms),
        "handoff.create" => create_handoff(tx, params, now_ms),
        "handoff.acknowledge" => acknowledge_handoff(tx, params, now_ms),
        "approval.request" => request_approval(tx, params, now_ms),
        "approval.decide" => decide_approval(tx, params, now_ms),
        "cost.record" => record_cost(tx, params, now_ms),
        "secret.register" => register_secret(tx, params, now_ms),
        "secret.revoke" => revoke_secret(tx, params, now_ms),
        _ => Err(not_found(format!("method not found: {method}"))),
    }
}

/// Executes one read-only method against the Engine connection.
pub fn query(
    conn: &Connection,
    root: &crate::paths::SwarmRoot,
    method: &str,
    params: &Value,
) -> Result<Value, RpcError> {
    match method {
        "swarm.get" => get_swarm(conn, params),
        "swarm.list" => list_swarms(conn),
        "swarm.goalHistory" => goal_history(conn, params),
        "swarm.finishPreview" => swarm_finish_preview(conn, params),
        "swarm.define" => define_swarm(root, params),
        "delegation.list" => list_delegations(conn, params),
        "delegation.lineage" => delegation_lineage(conn, params),
        "resource.status" => resource_status(conn, params),
        "resource.quotas" => resource_quotas(conn),
        "cost.attribution" => cost_attribution(conn, params),
        "resource.cleanupCheck" => resource_cleanup_check(conn, root, params),
        "archive.list" => {
            let archives = crate::archive::list_archives(root)
                .map_err(|e| RpcError::new(ErrorCode::Internal, format!("archive list: {e}")))?;
            Ok(json!({ "archives": archives }))
        }
        "archive.get" | "archive.export" => {
            let object = obj(params)?;
            let archive_id = req_str(object, "archiveId")?;
            match crate::archive::read_archive(root, archive_id) {
                Ok(doc) => Ok(json!({ "archive": doc })),
                Err(error) => Err(not_found(error)),
            }
        }
        "team.list" => {
            let teams = crate::archive::list_teams(root)
                .map_err(|e| RpcError::new(ErrorCode::Internal, format!("team list: {e}")))?;
            Ok(json!({ "teams": teams }))
        }
        "team.profile" => crate::profiles::get_profile(root, params).map_err(profile_error),
        "team.profile.diff" => crate::profiles::diff_profile(root, params).map_err(profile_error),
        "retro.list" => {
            let summaries = crate::retrospective::list_summaries(root)
                .map_err(|e| RpcError::new(ErrorCode::Internal, format!("retro list: {e}")))?;
            Ok(json!({ "retrospectives": summaries }))
        }
        "retro.get" | "retro.export" => {
            let object = obj(params)?;
            let retrospective_id = req_str(object, "retrospectiveId")?;
            match crate::retrospective::read_document(root, retrospective_id) {
                Ok(doc) => {
                    if method == "retro.export" {
                        Ok(json!({
                            "retrospective": doc,
                            "exportedAtMs": crate::util::now_ms(),
                            "metadataOnly": true,
                        }))
                    } else {
                        Ok(json!({ "retrospective": doc }))
                    }
                }
                Err(error) => Err(not_found(error)),
            }
        }
        "team.get" => {
            let object = obj(params)?;
            let team_id = req_str(object, "teamId")?;
            match crate::archive::read_team(root, team_id) {
                Ok(team) => Ok(json!({ "team": team })),
                Err(error) => Err(not_found(error)),
            }
        }
        "proposal.list" => list_proposals(conn, params),
        "dispute.list" => list_disputes(conn, params),
        "dispute.get" => get_dispute(conn, params),
        "member.grants" => member_grants(conn, params),
        "member.session.list" => list_member_sessions(conn, params),
        "task.list" => list_tasks(conn, params),
        "task.get" => get_task(conn, params),
        "message.list" => list_messages(conn, params),
        "action.list" => list_actions(conn, params),
        "handoff.list" => list_handoffs(conn, params),
        "template.list" => {
            let object = obj(params)?;
            let project = opt_str(object, "projectRoot");
            let catalog = crate::templates::load_catalog(root, project).map_err(invalid)?;
            Ok(crate::templates::list_json(&catalog))
        }
        "template.export" => {
            let object = obj(params)?;
            let id = object
                .get("templateId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("templateId must be a non-empty string"))?;
            let version = object.get("version").and_then(Value::as_i64);
            let project = opt_str(object, "projectRoot");
            let catalog = crate::templates::load_catalog(root, project).map_err(invalid)?;
            crate::templates::export_template(&catalog, id, version).map_err(|e| not_found(e))
        }
        "template.get" => {
            let object = obj(params)?;
            let id = object
                .get("templateId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("templateId must be a non-empty string"))?;
            let version = object.get("version").and_then(Value::as_i64);
            if object.get("version").is_some() && version.map(|v| v <= 0).unwrap_or(true) {
                return Err(invalid("version must be a positive integer"));
            }
            let project = opt_str(object, "projectRoot");
            let catalog = crate::templates::load_catalog(root, project).map_err(invalid)?;
            match crate::templates::get_template_from(&catalog, id, version) {
                Some(template) => {
                    Ok(json!({ "template": crate::templates::template_json(&template) }))
                }
                None => Err(not_found("template not found")),
            }
        }
        "coordinator.status" => coordinator_status(conn, params),
        "approval.list" => list_approvals(conn, params),
        "budget.status" => budget_status(conn, params),
        "audit.query" => audit_query(conn, params),
        "audit.export" => audit_export(conn, params),
        "deliverable.list" => list_deliverables(conn, params),
        "worker.assignment" => worker_assignment(conn, root, params),
        "worker.reviewAssignment" => worker_review_assignment(conn, params),
        "worker.list" => list_workers(conn, params),
        "sandbox.status" => Ok(crate::sandbox::status_json()),
        "secret.list" => list_secrets(conn, params),
        _ => Err(not_found(format!("method not found: {method}"))),
    }
}

fn planned_task_json(task: &PlannedTask) -> Value {
    json!({
        "ref": task.ref_id,
        "title": task.title,
        "description": task.description,
        "risk": task.risk,
        "priority": task.priority,
        "requiredCapabilities": task.required_capabilities,
        "acceptance": task.acceptance,
        "dependsOn": task.depends_on,
        "maxAttempts": task.max_attempts,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanMode {
    Software,
    Research,
    Documentation,
    Localization,
    ProductPlanning,
    Operations,
}

impl PlanMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Software => "software",
            _ => "research",
        }
    }

    fn scenario_id(self) -> &'static str {
        match self {
            Self::Documentation => "documentation",
            Self::Localization => "localization",
            Self::ProductPlanning => "product-planning",
            Self::Operations => "operations",
            _ => "research-analysis",
        }
    }

    fn parse(value: &str) -> Result<Self, RpcError> {
        match value {
            "software" => Ok(Self::Software),
            "research" => Ok(Self::Research),
            other => Err(invalid(format!("unknown plan mode {other:?}"))),
        }
    }

    fn from_template(template: Option<&crate::templates::TeamTemplate>) -> Self {
        match template.map(|t| t.plan_strategy.as_str()) {
            Some("research") => match template.map(|t| t.id.as_str()) {
                Some("documentation") => Self::Documentation,
                Some("localization") => Self::Localization,
                Some("product-planning") => Self::ProductPlanning,
                Some("operations") => Self::Operations,
                _ => Self::Research,
            },
            _ => Self::Software,
        }
    }
}

fn resolve_plan_mode(
    object: &serde_json::Map<String, Value>,
    template: Option<&crate::templates::TeamTemplate>,
) -> Result<(PlanMode, bool), RpcError> {
    match opt_str(object, "mode") {
        Some(mode) => Ok((PlanMode::parse(mode)?, true)),
        None => Ok((PlanMode::from_template(template), false)),
    }
}

/// Unified creation preview shared by natural-language, wizard and declarative-file entry points.
/// It never mutates Runtime state; callers turn the returned definition into `swarm.create` once
/// required confirmations (autonomy, budgetCny, reviewable acceptance) are supplied.
/// Read-only "how close is this project to done?" view combining tasks,
/// acceptance, approvals, active work and integration queue. It never closes
/// anything or fabricates readiness; every remaining blocker is actionable.
fn swarm_finish_preview(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let swarm = conn.query_row(
        "SELECT state,goal,budget_cny,spent_cny FROM swarms WHERE id=?1",
        params![swarm_id], |r| Ok((
            r.get::<_,String>(0)?, r.get::<_,String>(1)?, r.get::<_,f64>(2)?,
            r.get::<_,f64>(3)?,
        )),
    ).optional().map_err(internal)?.ok_or_else(|| not_found("swarm not found"))?;
    let (state, goal, budget, spent) = swarm;
    let pause_reason: Option<String> = load_swarm_pause_detail(conn, swarm_id)?
        .and_then(|d| d["reason"].as_str().map(str::to_string));
    let task_rows: Vec<(String,String,String,i64)> = {
        let mut stmt = conn.prepare("SELECT id,title,status,attempt FROM tasks WHERE swarm_id=?1 ORDER BY created_at_ms,id").map_err(internal)?;
        let mapped = stmt.query_map(params![swarm_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))
            .map_err(internal)?.collect::<Result<Vec<_>,_>>().map_err(internal)?;
        mapped
    };
    let incomplete: Vec<Value> = task_rows.iter().filter(|(_,_,status,_)| status != "completed" && status != "cancelled")
        .map(|(id,title,status,attempt)| json!({"taskId":id,"title":title,"status":status,"attempt":attempt})).collect();
    let blocked_tasks: Vec<Value> = task_rows.iter().filter(|(_,_,status,_)| matches!(status.as_str(), "paused"|"blocked"|"failed"))
        .map(|(id,title,status,attempt)| json!({"taskId":id,"title":title,"status":status,"attempt":attempt})).collect();
    let acceptance: Vec<Value> = {
        let mut stmt = conn.prepare(
            "SELECT c.criterion_id,c.status,c.updated_by,c.updated_at_ms FROM acceptance_states c \
             JOIN swarms s ON s.id=c.swarm_id WHERE c.swarm_id=?1",
        ).map_err(internal)?;
        let mapped = stmt.query_map(params![swarm_id], |r| Ok(json!({
            "criterionId":r.get::<_,String>(0)?,"status":r.get::<_,String>(1)?,
            "evaluatedBy":r.get::<_,Option<String>>(2)?,"updatedAtMs":r.get::<_,i64>(3)?
        }))).map_err(internal)?.collect::<Result<Vec<_>,_>>().map_err(internal)?;
        mapped
    };
    let pending_acceptance = acceptance.iter().filter(|a| a["status"] == "pending").count();
    let unsatisfied_acceptance: Vec<Value> = acceptance.iter().filter(|a| a["status"] != "satisfied").cloned().collect();
    let pending_approvals: Vec<String> = {
        let mut stmt = conn.prepare("SELECT id FROM approvals WHERE swarm_id=?1 AND status='pending' ORDER BY created_at_ms").map_err(internal)?;
        let mapped = stmt.query_map(params![swarm_id], |r| r.get::<_,String>(0))
            .map_err(internal)?.collect::<Result<Vec<_>,_>>().map_err(internal)?;
        mapped
    };
    let count = |sql: &str| -> i64 { conn.query_row(sql, params![swarm_id], |r| r.get(0)).unwrap_or(0) };
    let active_leases = count("SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'");
    let active_writers = count("SELECT COUNT(*) FROM task_writers WHERE swarm_id=?1 AND ended_at_ms IS NULL");
    let active_processes = count("SELECT COUNT(*) FROM supervised_processes p JOIN swarm_members m ON m.id=p.owner_id WHERE m.swarm_id=?1 AND p.owner_kind='swarm_member' AND p.state IN ('starting','running')");
    let queued_integration = count("SELECT COUNT(*) FROM integration_queue WHERE swarm_id=?1 AND status IN ('queued','integrating')");
    let mut next_actions: Vec<String> = Vec::new();
    if state == "paused" || state == "pause_requested" {
        next_actions.push(format!("resolve pause ({}), then swarm resume", pause_reason.unwrap_or_else(|| "unspecified".into())));
    }
    if !pending_approvals.is_empty() { next_actions.push(format!("approval.list and decide {} pending approval(s)", pending_approvals.len())); }
    if active_leases > 0 || active_writers > 0 { next_actions.push(format!("wait for active work: leases={active_leases}, writers={active_writers}")); }
    else if !incomplete.is_empty() {
        next_actions.push("continue tasks; launch missing workers or task.retry blocked/failed tasks after fixing cause".into());
    }
    if queued_integration > 0 { next_actions.push(format!("process {queued_integration} queued integration delivery item(s)")); }
    if pending_acceptance > 0 { next_actions.push(format!("independent reviewer must evaluate {pending_acceptance} pending acceptance criterion/criteria with real evidence")); }
    if !unsatisfied_acceptance.is_empty() && pending_acceptance == 0 { next_actions.push("resolve failed/blocked acceptance criteria with evidence-backed rework".into()); }
    let ready_to_deliver = matches!(state.as_str(), "running" | "completed")
        && incomplete.is_empty() && unsatisfied_acceptance.is_empty()
        && pending_approvals.is_empty() && active_leases == 0 && active_writers == 0
        && queued_integration == 0;
    if ready_to_deliver && state == "running" { next_actions.push("all tasks and acceptance are complete; confirm integration delivery and archive".into()); }
    Ok(json!({
        "swarmId":swarm_id,"state":state,"goal":goal,"budgetCny":budget,"budgetUnlimited":budget<=0.0,"spentCny":spent,
        "readyToDeliver":ready_to_deliver,"incompleteTasks":incomplete,"blockedTasks":blocked_tasks,
        "acceptance":acceptance,"pendingAcceptance":pending_acceptance,"unsatisfiedAcceptance":unsatisfied_acceptance,
        "pendingApprovalIds":pending_approvals,"activeLeases":active_leases,"activeWriters":active_writers,
        "activeProcesses":active_processes,"queuedIntegration":queued_integration,
        "nextActions":next_actions,
        "note":"read-only preview; never auto-completes tasks or evaluates acceptance",
    }))
}

fn define_swarm(root: &crate::paths::SwarmRoot, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let goal = req_str(object, "goal")?;
    let mut warnings: Vec<String> = Vec::new();
    let raw_acceptance = match object.get("acceptance") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(_) => return Err(invalid("acceptance must be an array")),
    };
    let mut acceptance = Vec::new();
    for (index, item) in raw_acceptance.iter().enumerate() {
        let criterion = item
            .as_object()
            .ok_or_else(|| invalid("acceptance criteria must be objects"))?;
        let text = criterion
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| invalid("acceptance criterion requires non-empty text"))?;
        let requires_user_confirmation = criterion_requires_user_confirmation(item);
        acceptance.push(json!({
            "id": criterion.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("c-{}", index + 1)),
            "text": text,
            "required": criterion.get("required").and_then(Value::as_bool).unwrap_or(true),
            "requiresUserConfirmation": requires_user_confirmation,
            "verificationMethod": criterion.get("verificationMethod").and_then(Value::as_str),
            "evidenceSource": criterion.get("evidenceSource").and_then(Value::as_str),
        }));
    }
    if acceptance.is_empty() {
        acceptance.push(json!({
            "id": "c-1",
            "text": format!("Outcome is demonstrated with verifiable evidence: {goal}"),
            "required": true,
        }));
        warnings.push(
            "acceptance criteria were inferred from the goal; clarify them before creating".into(),
        );
    }
    let project_root = opt_str(object, "projectRoot");
    let catalog = crate::templates::load_catalog(root, project_root).map_err(invalid)?;
    let requested_template = opt_str(object, "templateId");
    let template = match requested_template {
        Some("auto") => crate::templates::recommend_in_catalog(&catalog, goal),
        Some(id) => Some(
            crate::templates::get_template_from(&catalog, id, None)
                .ok_or_else(|| not_found(format!("template not found: {id}")))?,
        ),
        None => crate::templates::recommend_in_catalog(&catalog, goal),
    };
    if template.is_none() {
        warnings.push(
            "no team template matched this goal; choose templateId explicitly or rely on manual members"
                .into(),
        );
    }
    let topology = opt_str(object, "topology")
        .or_else(|| template.as_ref().map(|t| t.topology.as_str()))
        .unwrap_or("adaptiveHybrid");
    let budget_cny = match object.get("budgetCny") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .ok_or_else(|| invalid("budgetCny must be a non-negative number"))?,
        ),
    };
    let suggested_budget = template
        .as_ref()
        .map(|t| t.suggested_budget_cny)
        .unwrap_or(100.0);
    let max_members = opt_i64(object, "maxMembers", 16)?;
    let max_concurrency = opt_i64(
        object,
        "maxConcurrency",
        template.as_ref().map(|t| t.max_concurrency).unwrap_or(4),
    )?;
    let max_attempts = opt_i64(
        object,
        "maxAttempts",
        template.as_ref().map(|t| t.max_attempts).unwrap_or(3),
    )?;
    if max_members <= 0 || max_concurrency <= 0 || max_attempts <= 0 {
        return Err(invalid("limits must be positive integers"));
    }
    let (plan_mode, explicit_mode) = resolve_plan_mode(object, template.as_ref())?;
    let auto_plan = object
        .get("autoPlan")
        .and_then(Value::as_bool)
        .or_else(|| template.as_ref().map(|t| t.auto_plan))
        .unwrap_or(false)
        || explicit_mode;
    let planned: Vec<PlannedTask> = if object.get("tasks").is_some() {
        let (specs, _) = parse_plan_tasks(object.get("tasks"), goal, &acceptance, plan_mode)?;
        specs
    } else if auto_plan {
        plan_for_mode(plan_mode, goal, &acceptance)
    } else {
        Vec::new()
    };
    let autonomy = match opt_str(object, "autonomy") {
        Some(value @ ("guarded" | "autonomous" | "supervised")) => Some(value.to_string()),
        Some(other) => return Err(invalid(format!("unknown autonomy {other:?}"))),
        None => None,
    };
    let mut missing: Vec<&str> = Vec::new();
    if autonomy.is_none() {
        missing.push("autonomy");
    }
    if budget_cny.is_none() {
        missing.push("budgetCny");
    }
    let mut definition = serde_json::Map::new();
    definition.insert("goal".into(), json!(goal));
    definition.insert(
        "autonomy".into(),
        autonomy.clone().map(Value::String).unwrap_or(Value::Null),
    );
    definition.insert(
        "budgetCny".into(),
        budget_cny.map(Value::from).unwrap_or(Value::Null),
    );
    definition.insert("topology".into(), json!(topology));
    definition.insert("maxMembers".into(), json!(max_members));
    definition.insert("maxConcurrency".into(), json!(max_concurrency));
    definition.insert("maxAttempts".into(), json!(max_attempts));
    definition.insert("autoPlan".into(), json!(auto_plan));
    definition.insert("autoTeam".into(), json!(true));
    definition.insert("acceptance".into(), json!(acceptance));
    if let Some(template) = &template {
        definition.insert("templateId".into(), json!(template.id));
        definition.insert("templateVersion".into(), json!(template.version));
    }
    if explicit_mode {
        definition.insert("mode".into(), json!(plan_mode.as_str()));
    }
    if let Some(project) = project_root {
        definition.insert("projectRoot".into(), json!(project));
    }
    if let Some(base) = opt_str(object, "baseRef") {
        definition.insert("baseRef".into(), json!(base));
    }
    if let Some(dirs) = object.get("allowedDirs") {
        definition.insert("allowedDirs".into(), dirs.clone());
    }
    if let Some(tools) = object.get("allowedTools") {
        definition.insert("allowedTools".into(), tools.clone());
    }
    if let Some(actions) = object.get("allowedActionKinds") {
        definition.insert("allowedActionKinds".into(), actions.clone());
    }
    if !planned.is_empty() {
        definition.insert(
            "tasks".into(),
            Value::Array(planned.iter().map(planned_task_json).collect()),
        );
    }
    Ok(json!({
        "requiresConfirmation": true,
        "definition": Value::Object(definition),
        "missingConfirmations": missing,
        "warnings": warnings,
        "autonomyOptions": ["guarded", "autonomous", "supervised"],
        "suggestedBudgetCny": suggested_budget,
        "budgetProposal": {
            "suggestedCny": suggested_budget,
            "source": if object.get("budgetCny").is_some() { "explicitInput" }
                      else if template.is_some() { "templateSuggestion" } else { "runtimeDefault" },
            "confirmed": budget_cny.is_some(),
            "hardCap": budget_cny.is_some_and(|b| b > 0.0),
            "unlimitedIfZero": true,
            "note": "预览不会创建项目；预算必须由调用者明确确认，0 表示无上限，软提醒不等于硬上限",
        },
        "permissionBoundary": {
            "granted": false,
            "authority": "创建预览不授予任何权限；创建后仍须显式 member.grant / Secret Broker 最小范围与允许主机 / 沙箱校验",
            "requestedDirsNotGranted": object.get("allowedDirs").cloned().unwrap_or(Value::Null),
            "requestedToolsNotGranted": object.get("allowedTools").cloned().unwrap_or(Value::Null),
        },
        "template": template.as_ref().map(crate::templates::template_json),
        "planPreview": planned.iter().map(planned_task_json).collect::<Vec<_>>(),
    }))
}

fn swarm_exists(tx: &Transaction<'_>, id: &str) -> Result<bool, RpcError> {
    tx.query_row(
        "SELECT COUNT(*) FROM swarms WHERE id=?1",
        params![id],
        |r| r.get::<_, i64>(0),
    )
    .map(|n| n > 0)
    .map_err(internal)
}

fn create_swarm(
    tx: &Transaction<'_>,
    root: &crate::paths::SwarmRoot,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let goal = req_str(object, "goal")?;
    let autonomy = match opt_str(object, "autonomy").unwrap_or("guarded") {
        "guarded" => "guarded",
        "autonomous" => "autonomous",
        "supervised" => "supervised",
        other => return Err(invalid(format!("unknown autonomy {other:?}"))),
    };
    let requested_plan_mode = opt_str(object, "mode").map(PlanMode::parse).transpose()?;
    let requested_template = opt_str(object, "templateId");
    let auto_template = object
        .get("autoTemplate")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let project_root = opt_str(object, "projectRoot");
    let catalog = crate::templates::load_catalog(root, project_root).map_err(invalid)?;
    let template = match requested_template {
        Some("auto") => {
            crate::templates::recommend_in_catalog(&catalog, goal).ok_or_else(|| {
                invalid("no team template matched this goal; specify templateId explicitly")
            })?
        }
        Some(id) => {
            let latest = crate::templates::get_template_from(&catalog, id, None)
                .ok_or_else(|| not_found(format!("template not found: {id}")))?;
            if let Some(requested_version) = object.get("templateVersion").and_then(Value::as_i64) {
                if requested_version != latest.version {
                    crate::templates::get_template_from(&catalog, id, Some(requested_version))
                        .ok_or_else(|| {
                            conflict(format!(
                                "template {id} version {requested_version} is not available (latest {})",
                                latest.version
                            ))
                        })?
                } else {
                    latest
                }
            } else {
                latest
            }
        }
        None if auto_template => crate::templates::recommend_in_catalog(&catalog, goal)
            .ok_or_else(|| {
                invalid("no team template matched this goal; specify templateId explicitly")
            })?,
        None => {
            // Explicit templateVersion without templateId is only a legacy annotation.
            if let Some(version) = object.get("templateVersion").and_then(Value::as_i64) {
                if object.get("templateId").is_none() && version <= 0 {
                    return Err(invalid("templateVersion must be positive"));
                }
            }
            let topology = opt_str(object, "topology").unwrap_or("adaptiveHybrid");
            let budget_cny = opt_f64(object, "budgetCny", 100.0)?;
            let max_members = opt_i64(object, "maxMembers", 16)?;
            let max_concurrency = opt_i64(object, "maxConcurrency", 4)?;
            let max_attempts = opt_i64(object, "maxAttempts", 3)?;
            if max_members <= 0 || max_concurrency <= 0 || max_attempts <= 0 {
                return Err(invalid("limits must be positive integers"));
            }
            let explicit_auto_plan = object
                .get("autoPlan")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || requested_plan_mode.is_some();
            let plan_mode = requested_plan_mode.unwrap_or(PlanMode::Software);
            return finish_create_swarm(
                tx,
                object,
                goal,
                autonomy,
                topology,
                budget_cny,
                max_members,
                max_concurrency,
                max_attempts,
                None,
                explicit_auto_plan,
                plan_mode,
                now_ms,
            );
        }
    };
    if let Some(requested_version) = object.get("templateVersion").and_then(Value::as_i64) {
        if requested_version != template.version {
            return Err(conflict(format!(
                "template {} version {} is not available (selected version {})",
                template.id, requested_version, template.version
            )));
        }
    }
    let topology = opt_str(object, "topology").unwrap_or(template.topology.as_str());
    let budget_cny = if object.get("budgetCny").is_some() {
        opt_f64(object, "budgetCny", 100.0)?
    } else {
        if template.suggested_budget_cny > 100.0 {
            return Err(conflict(
                "template suggested budget exceeds the default 100 CNY creation authorization; pass budgetCny explicitly",
            ));
        }
        template.suggested_budget_cny
    };
    let max_members = opt_i64(object, "maxMembers", 16)?;
    let max_concurrency = if object.get("maxConcurrency").is_some() {
        opt_i64(object, "maxConcurrency", 4)?
    } else {
        template.max_concurrency
    };
    let max_attempts = if object.get("maxAttempts").is_some() {
        opt_i64(object, "maxAttempts", 3)?
    } else {
        template.max_attempts
    };
    if max_members <= 0 || max_concurrency <= 0 || max_attempts <= 0 {
        return Err(invalid("limits must be positive integers"));
    }
    let auto_plan = object
        .get("autoPlan")
        .and_then(Value::as_bool)
        .unwrap_or(template.auto_plan)
        || requested_plan_mode.is_some();
    let plan_mode = requested_plan_mode.unwrap_or_else(|| PlanMode::from_template(Some(&template)));
    finish_create_swarm(
        tx,
        object,
        goal,
        autonomy,
        topology,
        budget_cny,
        max_members,
        max_concurrency,
        max_attempts,
        Some(&template),
        auto_plan,
        plan_mode,
        now_ms,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_create_swarm(
    tx: &Transaction<'_>,
    object: &serde_json::Map<String, Value>,
    goal: &str,
    autonomy: &str,
    topology: &str,
    budget_cny: f64,
    max_members: i64,
    max_concurrency: i64,
    max_attempts: i64,
    template: Option<&crate::templates::TeamTemplate>,
    auto_plan: bool,
    plan_mode: PlanMode,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let parent_id = opt_str(object, "parentSwarmId").map(str::to_string);
    let mut allowed_action_kinds: Option<Vec<String>> = match object.get("allowedActionKinds") {
        None | Some(Value::Null) => None,
        Some(value) => Some(string_list(Some(value), "allowedActionKinds")?),
    };
    let mut max_concurrency = max_concurrency;
    let mut depth = 0i64;
    let mut child_project_root = opt_str(object, "projectRoot").map(str::to_string);
    let mut child_base_ref = opt_str(object, "baseRef").map(str::to_string);
    // (parent_id, allowed_caps, allowed_dirs, allowed_tools, reserved_budget, deadline)
    let mut delegation: Option<(
        String,
        Vec<String>,
        Vec<String>,
        Vec<String>,
        f64,
        Option<i64>,
    )> = None;
    if let Some(parent) = &parent_id {
        let parent_row: Option<(
            String,
            f64,
            f64,
            i64,
            Option<String>,
            Option<String>,
            i64,
            Option<String>,
        )> = tx
            .query_row(
                "SELECT state,budget_cny,spent_cny,recursion_depth,project_root,base_ref,max_concurrency,allowed_action_kinds_json \
                 FROM swarms WHERE id=?1",
                params![parent],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                },
            )
            .optional()
            .map_err(internal)?;
        let Some((
            parent_state,
            parent_budget,
            parent_spent,
            parent_depth,
            parent_project,
            parent_base,
            parent_concurrency,
            parent_allowed_actions_json,
        )) = parent_row
        else {
            return Err(not_found("parent swarm not found"));
        };
        if !matches!(parent_state.as_str(), "running" | "created") {
            return Err(conflict(format!(
                "parent swarm is {parent_state}; cannot delegate new work"
            )));
        }
        if has_non_running_ancestor(tx, parent)? {
            return Err(conflict("an ancestor swarm is paused or terminal"));
        }
        depth = parent_depth + 1;
        let depth_limit = max_recursion_depth(tx);
        if depth > depth_limit {
            return Err(conflict(format!(
                "recursion depth limit {depth_limit} exceeded"
            )));
        }
        if object.get("budgetCny").is_none() || budget_cny <= 0.0 {
            return Err(invalid(
                "delegated swarm requires an explicit positive budgetCny",
            ));
        }
        let reserved: f64 = tx
            .query_row(
                "SELECT COALESCE(SUM(CASE WHEN d.budget_cny>c.spent_cny THEN d.budget_cny-c.spent_cny ELSE 0 END),0) \
                 FROM delegations d JOIN swarms c ON c.id=d.child_swarm_id \
                 WHERE d.parent_swarm_id=?1 AND d.status IN ('active','rework')",
                params![parent],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if parent_budget > 0.0 && parent_spent + reserved + budget_cny > parent_budget + 1e-9 {
            return Err(conflict(format!(
                "delegation budget {budget_cny} exceeds parent remaining budget {}",
                (parent_budget - parent_spent - reserved).max(0.0)
            )));
        }
        if max_concurrency > parent_concurrency {
            if object.get("maxConcurrency").is_some() {
                return Err(conflict(
                    "delegation concurrency exceeds parent maxConcurrency",
                ));
            }
            max_concurrency = parent_concurrency;
        }
        if let Some(parent_project) = parent_project {
            if let Some(requested) = &child_project_root {
                if requested != &parent_project {
                    return Err(conflict(
                        "delegated swarm cannot expand project root beyond parent scope",
                    ));
                }
            } else {
                child_project_root = Some(parent_project);
            }
        }
        if child_base_ref.is_none() {
            child_base_ref = parent_base;
        }
        let (ceiling_caps, ceiling_dirs, ceiling_tools) = parent_delegation_ceiling(tx, parent)?;
        let req_caps = string_list(object.get("allowedCapabilities"), "allowedCapabilities")?;
        let req_dirs = string_list(object.get("allowedDirs"), "allowedDirs")?;
        let req_tools = string_list(object.get("allowedTools"), "allowedTools")?;
        let allowed_caps = narrow_to_ceiling(req_caps, &ceiling_caps, "capability")?;
        let allowed_dirs = narrow_to_ceiling(req_dirs, &ceiling_dirs, "allowedDir")?;
        let allowed_tools = narrow_to_ceiling(req_tools, &ceiling_tools, "allowedTool")?;
        if let Some(parent_actions_json) = parent_allowed_actions_json {
            let parent_actions: Vec<String> =
                parse_json(&parent_actions_json).as_array().map(|items| {
                    items.iter().filter_map(Value::as_str).map(str::to_string).collect()
                }).unwrap_or_default();
            let requested_actions = allowed_action_kinds.take().unwrap_or_default();
            for item in &requested_actions {
                if !parent_actions.iter().any(|allowed| allowed == item) {
                    return Err(conflict(format!(
                        "actionKind {item:?} exceeds parent delegation authorization"
                    )));
                }
            }
            // A delegated Swarm never inherits external action authorization unless its
            // parent explicitly delegates that exact kind.
            allowed_action_kinds = Some(requested_actions);
        }
        let deadline_at_ms = match object.get("deadlineAtMs") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let deadline = value
                    .as_i64()
                    .ok_or_else(|| invalid("deadlineAtMs must be an integer"))?;
                if deadline <= now_ms {
                    return Err(invalid("deadlineAtMs must be in the future"));
                }
                Some(deadline)
            }
        };
        delegation = Some((
            parent.clone(),
            allowed_caps,
            allowed_dirs,
            allowed_tools,
            budget_cny,
            deadline_at_ms,
        ));
    }
    if let (Some((_, caps, _, _, _, _)), Some(template)) = (&delegation, template) {
        if !caps.is_empty() {
            for role in &template.roles {
                for capability in &role.capabilities {
                    if !caps.iter().any(|allowed| allowed == capability.as_str()) {
                        return Err(conflict(format!(
                            "template role {} requires capability {capability:?} outside parent delegation ceiling",
                            role.role
                        )));
                    }
                }
            }
        }
    }
    let id = format!("sw-{}", uuid_v4());
    let criteria = match object.get("acceptance") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(_) => return Err(invalid("acceptance must be an array")),
    };
    let mut normalized = Vec::new();
    let mut criteria_events = Vec::new();
    for (index, item) in criteria.iter().enumerate() {
        let criterion_obj = item
            .as_object()
            .ok_or_else(|| invalid("acceptance criteria must be objects"))?;
        let text = criterion_obj
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| invalid("acceptance criterion requires non-empty text"))?;
        let criterion_id = criterion_obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("c-{}", index + 1));
        let required = criterion_obj
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let task_id = criterion_obj
            .get("taskId")
            .and_then(Value::as_str)
            .map(str::to_string);
        let requires_user_confirmation = criterion_requires_user_confirmation(item);
        normalized.push(json!({
            "id": criterion_id,
            "text": text,
            "required": required,
            "taskId": task_id,
            "requiresUserConfirmation": requires_user_confirmation,
            "verificationMethod": criterion_obj.get("verificationMethod").and_then(Value::as_str),
            "evidenceSource": criterion_obj.get("evidenceSource").and_then(Value::as_str),
        }));
        criteria_events.push(criterion_id);
    }
    let acceptance_json = serde_json::to_string(&normalized)
        .map_err(|e| invalid(format!("serialize acceptance: {e}")))?;
    let stored_template_id = template.map(|t| t.id.as_str());
    let stored_template_version = template
        .map(|t| t.version)
        .or_else(|| object.get("templateVersion").and_then(Value::as_i64));
    let integration_branch = if plan_mode != PlanMode::Software {
        None
    } else {
        Some(format!("swarm/{id}/integration"))
    };
    tx.execute(
        "INSERT INTO swarms(id,goal,goal_version,acceptance_json,autonomy,topology,template_id,template_version,\
         state,budget_cny,spent_cny,max_members,max_concurrency,max_attempts,recursion_depth,parent_swarm_id,\
         integration_branch,project_root,base_ref,created_at_ms,updated_at_ms,allowed_action_kinds_json) \
         VALUES(?1,?2,1,?3,?4,?5,?6,?7,'running',?8,0,?9,?10,?11,?12,?13,?14,?15,?16,?17,?17,?18)",
        params![
            id,
            goal,
            acceptance_json,
            autonomy,
            topology,
            stored_template_id,
            stored_template_version,
            budget_cny,
            max_members,
            max_concurrency,
            max_attempts,
            depth,
            parent_id,
            integration_branch,
            child_project_root.as_deref(),
            child_base_ref.as_deref(),
            now_ms,
            allowed_action_kinds.as_deref().map(json_array)
        ],
    )
    .map_err(tx_err)?;
    for criterion_id in &criteria_events {
        tx.execute(
            "INSERT INTO acceptance_states(swarm_id,criterion_id,status,evidence_json,updated_at_ms) \
             VALUES(?1,?2,'pending','{}',?3)",
            params![id, criterion_id, now_ms],
        )
        .map_err(tx_err)?;
    }
    let delegation_id = if let Some((parent, caps, dirs, tools, reserved_budget, deadline)) =
        &delegation
    {
        let delegation_id = format!("dg-{}", uuid_v4());
        tx.execute(
            "INSERT INTO delegations(id,parent_swarm_id,child_swarm_id,objective,acceptance_json,\
             allowed_capabilities_json,allowed_dirs_json,allowed_tools_json,budget_cny,deadline_at_ms,\
             status,created_at_ms,updated_at_ms) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'active',?11,?11)",
            params![
                delegation_id,
                parent,
                id,
                goal,
                acceptance_json,
                json_array(caps),
                json_array(dirs),
                json_array(tools),
                reserved_budget,
                deadline,
                now_ms
            ],
        )
        .map_err(tx_err)?;
        Some(delegation_id)
    } else {
        None
    };
    let mut events = vec![NewEvent::new(
        "swarm.created",
        json!({
            "swarmId": id,
            "goal": goal,
            "autonomy": autonomy,
            "topology": topology,
            "templateId": stored_template_id,
            "templateVersion": stored_template_version,
            "budgetCny": budget_cny,
            "maxMembers": max_members,
            "maxConcurrency": max_concurrency,
            "maxAttempts": max_attempts,
            "recursionDepth": depth,
            "parentSwarmId": parent_id,
            "allowedActionKinds": allowed_action_kinds,
            "delegationId": delegation_id,
            "creationSource": opt_str(object, "creationSource").unwrap_or("api"),
            "criteriaIds": criteria_events,
            "acceptance": normalized,
        }),
    )];
    if let (Some(delegation_id), Some((parent, caps, dirs, tools, reserved_budget, deadline))) =
        (&delegation_id, &delegation)
    {
        events.push(NewEvent::new(
            "delegation.created",
            json!({
                "delegationId": delegation_id,
                "parentSwarmId": parent,
                "childSwarmId": id,
                "objective": goal,
                "budgetCny": reserved_budget,
                "deadlineAtMs": deadline,
                "allowedCapabilities": caps,
                "allowedDirs": dirs,
                "allowedTools": tools,
                "recursionDepth": depth,
            }),
        ));
    }
    let mut created_members = Vec::new();
    if let Some(template) = template {
        let auto_team = object
            .get("autoTeam")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let allowed_dirs = match &delegation {
            Some((_, _, dirs, _, _, _)) => dirs.clone(),
            None => string_list(object.get("allowedDirs"), "allowedDirs")?,
        };
        let allowed_tools = match &delegation {
            Some((_, _, _, tools, _, _)) => tools.clone(),
            None => string_list(object.get("allowedTools"), "allowedTools")?,
        };
        if auto_team {
            if (template.roles.len() as i64) > max_members {
                return Err(conflict("swarm member limit reached"));
            }
            for role in &template.roles {
                let member_id = format!("m-{}", uuid_v4());
                let capabilities: Vec<String> =
                    role.capabilities.iter().map(|c| c.to_string()).collect();
                tx.execute(
                    "INSERT INTO swarm_members(id,swarm_id,role,kind,name,capabilities_json,allowed_dirs_json,\
                     allowed_tools_json,model,status,budget_cny,spent_cny,created_at_ms,updated_at_ms) \
                     VALUES(?1,?2,?3,'ephemeral',?4,?5,?6,?7,NULL,'idle',0,0,?8,?8)",
                    params![
                        member_id,
                        id,
                        role.role,
                        role.name,
                        json_array(&capabilities),
                        json_array(&allowed_dirs),
                        json_array(&allowed_tools),
                        now_ms
                    ],
                )
                .map_err(tx_err)?;
                events.push(NewEvent::new(
                    "member.added",
                    json!({
                        "swarmId": id,
                        "memberId": member_id,
                        "role": role.role,
                        "name": role.name,
                        "kind": "ephemeral",
                        "capabilities": capabilities,
                        "model": Value::Null,
                        "fromTemplate": template.id,
                    }),
                ));
                created_members.push(json!({
                    "memberId": member_id,
                    "role": role.role,
                    "name": role.name,
                    "capabilities": capabilities,
                }));
            }
        }
        events.push(NewEvent::new(
            "template.applied",
            json!({
                "swarmId": id,
                "templateId": template.id,
                "templateVersion": template.version,
                "source": template.source,
                "autoPlan": auto_plan,
                "autoTeam": auto_team,
                "roles": template.roles.iter().map(crate::templates::role_json).collect::<Vec<_>>(),
                "memberIds": created_members
                    .iter()
                    .filter_map(|m| m["memberId"].as_str())
                    .collect::<Vec<_>>(),
            }),
        ));
    }
    let plan_tasks = if auto_plan || object.get("tasks").is_some() {
        let (planned, plan_events, _) = plan_and_insert_tasks(
            tx,
            &id,
            goal,
            &normalized,
            object.get("tasks"),
            plan_mode,
            now_ms,
        )?;
        events.extend(plan_events);
        Some(planned)
    } else {
        None
    };
    Ok((
        json!({
            "swarmId": id,
            "state": "running",
            "integrationBranch": integration_branch,
            "criteria": normalized,
            "workerAction": if stored_template_id == Some("software-delivery") && child_project_root.is_some() && !created_members.is_empty() && plan_tasks.is_some() { Some("swarm launch") } else { None },
            "tasks": plan_tasks.unwrap_or_default(),
            "template": template.map(|t| json!({
                "id": t.id,
                "version": t.version,
                "source": t.source,
                "roles": t.roles.iter().map(crate::templates::role_json).collect::<Vec<_>>(),
                "members": created_members,
            })),
        }),
        events,
    ))
}

fn swarm_state(
    tx: &Transaction<'_>,
    swarm_id: &str,
) -> Result<(String, f64, f64, i64, i64, i64), RpcError> {
    tx.query_row(
        "SELECT state,budget_cny,spent_cny,max_members,max_concurrency,max_attempts FROM swarms WHERE id=?1",
        params![swarm_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    )
    .optional()
    .map_err(internal)?
    .ok_or_else(|| not_found("swarm not found"))
}

const SWARM_PAUSE_REASON_KEY_PREFIX: &str = "swarm_pause_reason:";

fn swarm_pause_reason_key(swarm_id: &str) -> String {
    format!("{SWARM_PAUSE_REASON_KEY_PREFIX}{swarm_id}")
}

fn store_swarm_pause_detail(
    tx: &Transaction<'_>,
    swarm_id: &str,
    detail: &Value,
) -> Result<(), RpcError> {
    tx.execute(
        "INSERT INTO runtime_meta(key,value) VALUES(?1,?2) \
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![swarm_pause_reason_key(swarm_id), detail.to_string()],
    )
    .map_err(tx_err)?;
    Ok(())
}

fn clear_swarm_pause_detail(tx: &Transaction<'_>, swarm_id: &str) -> Result<(), RpcError> {
    tx.execute(
        "DELETE FROM runtime_meta WHERE key=?1",
        params![swarm_pause_reason_key(swarm_id)],
    )
    .map_err(tx_err)?;
    Ok(())
}

fn load_swarm_pause_detail(conn: &Connection, swarm_id: &str) -> Result<Option<Value>, RpcError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM runtime_meta WHERE key=?1",
            params![swarm_pause_reason_key(swarm_id)],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    Ok(raw.and_then(|text| serde_json::from_str(&text).ok()))
}

fn swarm_paused_for_exhausted(tx: &Transaction<'_>, swarm_id: &str) -> Result<bool, RpcError> {
    Ok(load_swarm_pause_detail(tx, swarm_id)?
        .and_then(|detail| {
            detail
                .get("reason")
                .filter(|_| detail.get("pauseId").is_none())
                .and_then(Value::as_str)
                .map(|reason| reason == "attempts_exhausted")
        })
        .unwrap_or(false))
}

/// Paused tasks whose attempt count has reached their effective attempt cap.
fn retry_exhausted_task_ids(tx: &Connection, swarm_id: &str) -> Result<Vec<String>, RpcError> {
    let mut stmt = tx
        .prepare(
            "SELECT t.id FROM tasks t JOIN swarms s ON s.id=t.swarm_id \
             WHERE t.swarm_id=?1 AND t.status='paused' \
               AND NOT EXISTS (SELECT 1 FROM task_interrupts WHERE task_id=t.id) \
               AND t.attempt >= COALESCE(t.max_attempts, s.max_attempts) \
             ORDER BY t.created_at_ms ASC, t.id ASC",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![swarm_id], |r| r.get::<_, String>(0))
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    Ok(rows)
}

/// True when at least one task can still make progress without user intervention:
/// an active lease, an in-flight task, an active child Swarm, or a dependency-satisfied
/// pending/ready/rework task within its attempt and hard-budget limits.
fn swarm_has_progressable_work(tx: &Connection, swarm_id: &str) -> Result<bool, RpcError> {
    let active_leases: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if active_leases > 0 {
        return Ok(true);
    }
    let active_children: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM swarms WHERE parent_swarm_id=?1 \
             AND state IN ('running','created','pause_requested')",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if active_children > 0 {
        return Ok(true);
    }
    let in_flight: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE swarm_id=?1 \
             AND status IN ('assigned','in_progress','review')",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if in_flight > 0 {
        return Ok(true);
    }
    let (swarm_budget, swarm_spent): (f64, f64) = tx
        .query_row(
            "SELECT budget_cny,spent_cny FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(internal)?;
    if swarm_budget > 0.0 && swarm_spent >= swarm_budget - 1e-9 {
        return Ok(false);
    }
    let candidates: Vec<(String, i64, i64, f64, f64)> = {
        let mut stmt = tx
            .prepare(
                "SELECT t.id,t.attempt,COALESCE(t.max_attempts,s.max_attempts),\
                 t.budget_cny,t.spent_cny FROM tasks t JOIN swarms s ON s.id=t.swarm_id \
                 WHERE t.swarm_id=?1 AND t.status IN ('pending','ready','rework') \
                 ORDER BY t.created_at_ms ASC, t.id ASC",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![swarm_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    for (task_id, attempt, max_attempts, task_budget, task_spent) in candidates {
        if attempt >= max_attempts {
            continue;
        }
        if task_budget > 0.0 && task_spent >= task_budget - 1e-9 {
            continue;
        }
        if task_ready(tx, &task_id)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Pauses a running Swarm once no task can progress and at least one paused task has
/// exhausted its retry allowance. Tasks, attempts, fencing history and budgets are left
/// untouched so an explicit `task.retry` can reopen one selected task.
fn maybe_pause_exhausted_swarm(
    tx: &Transaction<'_>,
    swarm_id: &str,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<bool, RpcError> {
    let state: Option<String> = tx
        .query_row(
            "SELECT state FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    if state.as_deref() != Some("running") {
        return Ok(false);
    }
    let exhausted = retry_exhausted_task_ids(tx, swarm_id)?;
    if exhausted.is_empty() {
        return Ok(false);
    }
    // Safety: never race live leases, registered writers, supervised processes or a
    // delegation that already blocks continuation.
    let active_leases: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if active_leases > 0 {
        return Ok(false);
    }
    if active_writers(tx, swarm_id)? || supervised_writers(tx, swarm_id)? {
        return Ok(false);
    }
    if delegation_block_reason(tx, swarm_id, now_ms)?.is_some() {
        return Ok(false);
    }
    if swarm_has_progressable_work(tx, swarm_id)? {
        return Ok(false);
    }
    let changed = tx
        .execute(
            "UPDATE swarms SET state='paused', pause_requested_at_ms=NULL, \
             pause_deadline_at_ms=NULL, updated_at_ms=?1 WHERE id=?2 AND state='running'",
            params![now_ms, swarm_id],
        )
        .map_err(tx_err)?;
    if changed == 0 {
        return Ok(false);
    }
    tx.execute(
        "UPDATE swarm_members SET status='paused', updated_at_ms=?1 \
         WHERE swarm_id=?2 AND status='busy'",
        params![now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    let blocked_reason =
        "no progressable tasks remain; all remaining work is blocked by retry-exhausted tasks";
    let hint = "Fix the failure, then call task.retry with an exhausted taskId to grant one attempt and resume. Launch missing workers with swarm launch. Resume alone cannot add attempts.";
    let detail = json!({
        "reason": "attempts_exhausted",
        "requestedBy": "runtime", "source": "scheduler",
        "swarmId": swarm_id,
        "blockedReason": blocked_reason,
        "exhaustedTaskIds": exhausted,
        "actionRequired": "task.retry",
        "hint": hint,
        "atMs": now_ms,
    });
    store_swarm_pause_detail(tx, swarm_id, &detail)?;
    events.push(NewEvent::new(
        "swarm.paused",
        json!({
            "swarmId": swarm_id,
            "state": "paused",
            "revokedLeases": 0,
            "reason": "attempts_exhausted",
            "requestedBy": "runtime", "source": "scheduler",
            "blockedReason": blocked_reason,
            "exhaustedTaskIds": detail["exhaustedTaskIds"],
            "actionRequired": "task.retry",
            "hint": hint,
            "atMs": now_ms,
        }),
    ));
    Ok(true)
}

/// Reopens a Swarm that was auto-paused only because every remaining task was retry-exhausted.
/// It never touches tasks or budgets itself; callers requeue the task(s) they selected.
fn resume_auto_paused_swarm(
    tx: &Transaction<'_>,
    swarm_id: &str,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<bool, RpcError> {
    let state: Option<String> = tx
        .query_row(
            "SELECT state FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    if state.as_deref() != Some("paused") || !swarm_paused_for_exhausted(tx, swarm_id)? {
        return Ok(false);
    }
    if has_non_running_ancestor(tx, swarm_id)? {
        return Ok(false);
    }
    if delegation_block_reason(tx, swarm_id, now_ms)?.is_some() {
        return Ok(false);
    }
    if supervised_writers(tx, swarm_id)? || active_writers(tx, swarm_id)? {
        return Ok(false);
    }
    let active_leases: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if active_leases > 0 {
        return Ok(false);
    }
    let changed = tx
        .execute(
            "UPDATE swarms SET state='running', pause_requested_at_ms=NULL, \
             pause_deadline_at_ms=NULL, updated_at_ms=?1 WHERE id=?2 AND state='paused'",
            params![now_ms, swarm_id],
        )
        .map_err(tx_err)?;
    if changed == 0 {
        return Ok(false);
    }
    clear_swarm_pause_detail(tx, swarm_id)?;
    tx.execute(
        "UPDATE swarm_members SET status='idle', updated_at_ms=?1 \
         WHERE swarm_id=?2 AND status='paused'",
        params![now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    events.push(NewEvent::new(
        "swarm.resumed",
        json!({
            "swarmId": swarm_id,
            "reason": "attempts_exhausted_recovered",
            "atMs": now_ms,
        }),
    ));
    Ok(true)
}

fn add_member(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let (state, _budget, _spent, max_members, _max_conc, _max_att) = swarm_state(tx, swarm_id)?;
    if !matches!(state.as_str(), "running" | "created") {
        return Err(conflict(format!("swarm is {state}")));
    }
    let role = req_str(object, "role")?;
    let name = req_str(object, "name")?;
    let kind = match opt_str(object, "kind").unwrap_or("ephemeral") {
        "persistent" => "persistent",
        "ephemeral" => "ephemeral",
        "attached" => "attached",
        other => return Err(invalid(format!("unknown member kind {other:?}"))),
    };
    let count: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM swarm_members WHERE swarm_id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if count >= max_members {
        return Err(conflict("swarm member limit reached"));
    }
    let capabilities = string_list(object.get("capabilities"), "capabilities")?;
    let allowed_dirs = string_list(object.get("allowedDirs"), "allowedDirs")?;
    let allowed_tools = string_list(object.get("allowedTools"), "allowedTools")?;
    validate_child_grants(tx, swarm_id, &capabilities, &allowed_dirs, &allowed_tools)?;
    let session_id = opt_str(object, "sessionId");
    if kind == "attached" && session_id.is_none() {
        return Err(invalid("attached members require an explicit sessionId"));
    }
    let budget_cny = opt_f64(object, "budgetCny", 0.0)?;
    let id = format!("m-{}", uuid_v4());
    tx.execute(
        "INSERT INTO swarm_members(id,swarm_id,role,kind,name,capabilities_json,allowed_dirs_json,\
         allowed_tools_json,model,session_id,status,budget_cny,spent_cny,created_at_ms,updated_at_ms) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'idle',?11,0,?12,?12)",
        params![
            id,
            swarm_id,
            role,
            kind,
            name,
            json_array(&capabilities),
            json_array(&allowed_dirs),
            json_array(&allowed_tools),
            opt_str(object, "model"),
            session_id,
            budget_cny,
            now_ms
        ],
    )
    .map_err(tx_err)?;
    let node_id = opt_str(object, "nodeId");
    if let Some(node) = node_id {
        if kind == "attached" {
            return Err(invalid("attached sessions cannot bind a remote worker"));
        }
        let bound = tx.execute(
            "UPDATE swarm_members SET node_id=?1 WHERE id=?2 AND EXISTS
             (SELECT 1 FROM remote_nodes WHERE node_id=?1 AND status NOT IN ('revoked','suspended'))",
            params![node,id],
        ).map_err(tx_err)?;
        if bound != 1 {
            return Err(conflict("remote node not registered or unavailable"));
        }
    }
    let mut events = vec![NewEvent::new(
        "member.added",
        json!({
            "swarmId": swarm_id,
            "memberId": id,
            "nodeId": node_id,
            "role": role,
            "name": name,
            "kind": kind,
            "capabilities": capabilities,
            "model": opt_str(object, "model"),
            "attachedSessionId": session_id,
        }),
    )];
    // A newly joined idle member can immediately take ready work.
    schedule_swarm(tx, swarm_id, now_ms, &mut events)?;
    Ok((
        json!({ "memberId": id, "status": "idle", "role": role }),
        events,
    ))
}

fn attach_member(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let object_map = Some(object);
    let session_id = object_map
        .and_then(|map| map.get("sessionId"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid("attached session requires explicit sessionId"))?;
    let mut added = json!({
        "swarmId": req_str(object, "swarmId")?,
        "role": opt_str(object, "role").unwrap_or("attached"),
        "name": opt_str(object, "name").unwrap_or("attached-session"),
        "kind": "attached",
        "sessionId": session_id,
    });
    // Attached sessions never inherit the host session's permissions; only
    // explicitly listed capabilities/dirs/tools/budget are delegated.
    for field in [
        "capabilities",
        "allowedDirs",
        "allowedTools",
        "budgetCny",
        "model",
    ] {
        if let Some(value) = object_map.and_then(|map| map.get(field)) {
            added[field] = value.clone();
        }
    }
    let (created, mut events) = add_member(tx, &added, now_ms)?;
    let member_id = created["memberId"].as_str().unwrap_or("").to_string();
    events.push(NewEvent::new(
        "member.attached",
        json!({
            "swarmId": added["swarmId"],
            "memberId": member_id,
            "sessionId": session_id,
            "delegated": {
                "capabilities": added.get("capabilities").cloned().unwrap_or(json!([])),
                "allowedDirs": added.get("allowedDirs").cloned().unwrap_or(json!([])),
                "allowedTools": added.get("allowedTools").cloned().unwrap_or(json!([])),
                "budgetCny": added.get("budgetCny").cloned().unwrap_or(json!(0.0)),
            },
            "inheritsSessionPermissions": false,
        }),
    ));
    Ok((
        json!({
            "memberId": member_id,
            "kind": "attached",
            "sessionId": session_id,
            "permissionsInherited": false,
        }),
        events,
    ))
}

fn member_grants(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let member_id = req_str(object, "memberId")?;
    let row: Option<(String, String, String, String, String)> = conn
        .query_row(
            "SELECT swarm_id,role,name,capabilities_json,allowed_dirs_json FROM swarm_members WHERE id=?1",
            params![member_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(internal)?;
    let Some((swarm_id, role, name, capabilities_json, allowed_dirs_json)) = row else {
        return Err(not_found("member not found"));
    };
    let allowed_tools_json: String = conn
        .query_row(
            "SELECT allowed_tools_json FROM swarm_members WHERE id=?1",
            params![member_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let pattern = format!("%{member_id}%");
    let history = list_rows(
        conn,
        "SELECT seq,occurred_at_ms,payload_json FROM events \
         WHERE kind='member.grants_changed' AND payload_json LIKE ?1 \
         ORDER BY seq DESC LIMIT 100",
        &[&pattern],
        |r| {
            let payload = parse_json(&r.get::<_, String>(2)?);
            if payload["memberId"].as_str() != Some(member_id) {
                return Ok(Value::Null);
            }
            Ok(json!({
                "seq": r.get::<_, i64>(0)?,
                "atMs": r.get::<_, i64>(1)?,
                "payload": payload,
            }))
        },
    )?
    .into_iter()
    .filter(|v| !v.is_null())
    .collect::<Vec<_>>();
    Ok(json!({
        "memberId": member_id,
        "swarmId": swarm_id,
        "role": role,
        "name": name,
        "capabilities": parse_json(&capabilities_json),
        "allowedDirs": parse_json(&allowed_dirs_json),
        "allowedTools": parse_json(&allowed_tools_json),
        "history": history,
    }))
}

fn member_grant_field(
    object: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<Vec<String>>, RpcError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut out = Vec::new();
            for item in items {
                let value = item
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| invalid(format!("{key} entries must be non-empty strings")))?;
                if !out.iter().any(|existing: &String| existing == value) {
                    out.push(value.to_string());
                }
            }
            Ok(Some(out))
        }
        Some(_) => Err(invalid(format!("{key} must be an array of strings"))),
    }
}

fn grant_member(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
    grant: bool,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let member_id = req_str(object, "memberId")?;
    let row: Option<(String, Option<String>, String, String, String)> = tx
        .query_row(
            "SELECT swarm_id,model,capabilities_json,allowed_dirs_json,allowed_tools_json \
             FROM swarm_members WHERE id=?1",
            params![member_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((swarm_id, _model, caps_json, dirs_json, tools_json)) = row else {
        return Err(not_found("member not found"));
    };
    let caps_in = member_grant_field(object, "capabilities")?;
    let dirs_in = member_grant_field(object, "allowedDirs")?;
    let tools_in = member_grant_field(object, "allowedTools")?;
    if caps_in.is_none() && dirs_in.is_none() && tools_in.is_none() {
        return Err(invalid(
            "member.grant/revoke requires capabilities, allowedDirs or allowedTools",
        ));
    }
    let before_caps: Vec<String> = serde_json::from_str(&caps_json).unwrap_or_default();
    let before_dirs: Vec<String> = serde_json::from_str(&dirs_json).unwrap_or_default();
    let before_tools: Vec<String> = serde_json::from_str(&tools_json).unwrap_or_default();

    let apply =
        |before: &[String], requested: &Option<Vec<String>>| -> (Vec<String>, Vec<String>) {
            let mut after = before.to_vec();
            let mut changed = Vec::new();
            if let Some(requested) = requested {
                for item in requested {
                    if grant {
                        if !after.contains(item) {
                            after.push(item.clone());
                            changed.push(item.clone());
                        }
                    } else if let Some(pos) = after.iter().position(|existing| existing == item) {
                        after.remove(pos);
                        changed.push(item.clone());
                    }
                }
            }
            (after, changed)
        };
    let (after_caps, changed_caps) = apply(&before_caps, &caps_in);
    let (after_dirs, changed_dirs) = apply(&before_dirs, &dirs_in);
    let (after_tools, changed_tools) = apply(&before_tools, &tools_in);
    if grant {
        validate_child_grants(tx, &swarm_id, &after_caps, &after_dirs, &after_tools)?;
    }
    if !grant {
        for (requested, before, label) in [
            (&caps_in, &before_caps, "capability"),
            (&dirs_in, &before_dirs, "allowedDir"),
            (&tools_in, &before_tools, "allowedTool"),
        ] {
            if let Some(requested) = requested {
                for item in requested {
                    if !before.contains(item) {
                        return Err(conflict(format!(
                            "cannot revoke {label} {item:?}: member does not hold it"
                        )));
                    }
                }
            }
        }
    }
    let changed = !changed_caps.is_empty() || !changed_dirs.is_empty() || !changed_tools.is_empty();
    let action = if grant { "grant" } else { "revoke" };
    if !changed {
        return Ok((
            json!({
                "memberId": member_id,
                "swarmId": swarm_id,
                "changed": false,
                "capabilities": before_caps,
                "allowedDirs": before_dirs,
                "allowedTools": before_tools,
            }),
            Vec::new(),
        ));
    }
    let granted_by = opt_str(object, "grantedBy").unwrap_or("user");
    let reason = opt_str(object, "reason").unwrap_or("").to_string();
    tx.execute(
        "UPDATE swarm_members SET capabilities_json=?1,allowed_dirs_json=?2,allowed_tools_json=?3,\
         updated_at_ms=?4 WHERE id=?5",
        params![
            json_array(&after_caps),
            json_array(&after_dirs),
            json_array(&after_tools),
            now_ms,
            member_id
        ],
    )
    .map_err(tx_err)?;
    let mut events = vec![NewEvent::new(
        "member.grants_changed",
        json!({
            "swarmId": swarm_id,
            "memberId": member_id,
            "action": action,
            "capabilitiesBefore": before_caps,
            "capabilitiesAfter": after_caps,
            "addedCapabilities": if grant { changed_caps.clone() } else { Vec::<String>::new() },
            "removedCapabilities": if grant { Vec::<String>::new() } else { changed_caps.clone() },
            "allowedDirsBefore": before_dirs,
            "allowedDirsAfter": after_dirs,
            "changedDirs": changed_dirs,
            "allowedToolsBefore": before_tools,
            "allowedToolsAfter": after_tools,
            "changedTools": changed_tools,
            "grantedBy": granted_by,
            "reason": reason,
            "changedAtMs": now_ms,
        }),
    )];
    let mut released_tasks = Vec::new();
    if !grant && !changed_caps.is_empty() {
        // Revocation immediately fences active work that now exceeds the member's grants.
        let leases: Vec<(String, String, String, String, i64)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT l.lease_id,l.task_id,l.swarm_id,t.required_capabilities_json,l.fencing_token \
                     FROM task_leases l JOIN tasks t ON t.id=l.task_id \
                     WHERE l.member_id=?1 AND l.status='active'",
                )
                .map_err(internal)?;
            let rows = stmt
                .query_map(params![member_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })
                .map_err(internal)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(internal)?;
            rows
        };
        for (lease_id, task_id, lease_swarm, required_json, token) in leases {
            let required: Vec<String> = serde_json::from_str(&required_json).unwrap_or_default();
            let missing: Vec<&String> = required
                .iter()
                .filter(|need| !after_caps.iter().any(|cap| cap == *need || cap == "*"))
                .collect();
            if missing.is_empty() {
                continue;
            }
            tx.execute(
                "UPDATE task_leases SET status='revoked', ended_at_ms=?1 WHERE lease_id=?2",
                params![now_ms, lease_id],
            )
            .map_err(tx_err)?;
            tx.execute(
                "UPDATE tasks SET status='rework', assignee_member_id=NULL, lease_id=NULL, updated_at_ms=?1 WHERE id=?2",
                params![now_ms, task_id],
            )
            .map_err(tx_err)?;
            events.push(NewEvent::new(
                "task.capability_revoked",
                json!({
                    "swarmId": lease_swarm,
                    "taskId": task_id,
                    "memberId": member_id,
                    "leaseId": lease_id,
                    "fencingToken": token,
                    "missingCapabilities": missing,
                    "reason": "member capability grant revoked",
                }),
            ));
            released_tasks.push(json!({
                "taskId": task_id,
                "leaseId": lease_id,
                "missingCapabilities": missing,
            }));
        }
        if !released_tasks.is_empty() {
            tx.execute(
                "UPDATE swarm_members SET status='idle', updated_at_ms=?1 WHERE id=?2 AND status='busy'",
                params![now_ms, member_id],
            )
            .map_err(tx_err)?;
            schedule_swarm(tx, &swarm_id, now_ms, &mut events)?;
        }
    }
    schedule_swarm(tx, &swarm_id, now_ms, &mut events)?;
    Ok((
        json!({
            "memberId": member_id,
            "swarmId": swarm_id,
            "changed": true,
            "capabilities": after_caps,
            "allowedDirs": after_dirs,
            "allowedTools": after_tools,
            "releasedTasks": released_tasks,
        }),
        events,
    ))
}

fn set_member_status(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let member_id = req_str(object, "memberId")?;
    let status = req_str(object, "status")?;
    if !matches!(status, "idle" | "paused" | "stopped") {
        return Err(invalid("status must be idle, paused or stopped"));
    }
    let swarm_id: Option<String> = tx
        .query_row(
            "SELECT swarm_id FROM swarm_members WHERE id=?1",
            params![member_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let Some(swarm_id) = swarm_id else {
        return Err(not_found("member not found"));
    };
    if status == "stopped" || status == "paused" {
        tx.execute(
            "UPDATE task_leases SET status='revoked', ended_at_ms=?1 \
             WHERE member_id=?2 AND status='active'",
            params![now_ms, member_id],
        )
        .map_err(tx_err)?;
        tx.execute(
            "UPDATE tasks SET status='paused', updated_at_ms=?1 \
             WHERE assignee_member_id=?2 AND status IN ('assigned','in_progress','review')",
            params![now_ms, member_id],
        )
        .map_err(tx_err)?;
    }
    tx.execute(
        "UPDATE swarm_members SET status=?1, updated_at_ms=?2 WHERE id=?3",
        params![status, now_ms, member_id],
    )
    .map_err(tx_err)?;
    let mut events = vec![NewEvent::new(
        "member.status_changed",
        json!({ "swarmId": swarm_id, "memberId": member_id, "status": status }),
    )];
    if status == "idle" {
        schedule_swarm(tx, &swarm_id, now_ms, &mut events)?;
    }
    Ok((json!({ "memberId": member_id, "status": status }), events))
}

struct PlannedTask {
    ref_id: String,
    title: String,
    description: String,
    risk: String,
    priority: i64,
    max_attempts: Option<i64>,
    required_capabilities: Vec<String>,
    required_dirs: Vec<String>,
    required_tools: Vec<String>,
    acceptance: Vec<Value>,
    depends_on: Vec<String>,
}

fn plan_for_mode(mode: PlanMode, goal: &str, acceptance: &[Value]) -> Vec<PlannedTask> {
    match mode {
        PlanMode::Software => plan_mode_software(goal, acceptance),
        scenario => {
            let mut tasks = plan_mode_research(goal, acceptance);
            if let Some(steps) = crate::templates::scenario_steps(scenario.scenario_id()) {
                for (index, (task, step)) in tasks.iter_mut().zip(steps).enumerate() {
                    let suffix = if index == 2 { ": " } else { " for the goal: " };
                    task.description =
                        research_description(&format!("{step}{suffix}{goal}"), acceptance);
                }
            }
            tasks
        }
    }
}

fn research_description(base: &str, acceptance: &[Value]) -> String {
    let mut description = base.to_string();
    if !acceptance.is_empty() {
        description.push_str("\n\nAcceptance criteria:");
        for criterion in acceptance {
            if let Some(text) = criterion.get("text").and_then(Value::as_str) {
                description.push_str(&format!("\n- {text}"));
            }
        }
    }
    description
}

fn plan_mode_research(goal: &str, acceptance: &[Value]) -> Vec<PlannedTask> {
    let task = |ref_id: &str,
                title: String,
                base: String,
                risk: &str,
                priority: i64,
                capability: &str,
                depends_on: Vec<String>| PlannedTask {
        ref_id: ref_id.into(),
        title,
        description: research_description(&base, acceptance),
        risk: risk.into(),
        priority,
        max_attempts: None,
        required_capabilities: vec![capability.into()],
        required_dirs: Vec::new(),
        required_tools: Vec::new(),
        acceptance: Vec::new(),
        depends_on,
    };
    vec![
        task(
            "research",
            format!("Research: {goal}"),
            format!(
                "Collect source-backed facts with citations, dates, amounts and currencies for the goal: {goal}"
            ),
            "medium",
            10,
            "research",
            Vec::new(),
        ),
        task(
            "analyze",
            format!("Analyze: {goal}"),
            format!(
                "Analyze the collected research, separate facts from assumptions and produce the report for the goal: {goal}"
            ),
            "medium",
            8,
            "analysis",
            vec!["research".into()],
        ),
        task(
            "review",
            format!("Review: {goal}"),
            format!(
                "Independently review the research and analysis deliverables against the goal and acceptance criteria, recording discrepancies and gaps: {goal}"
            ),
            "low",
            6,
            "review",
            vec!["analyze".into()],
        ),
        task(
            "verify",
            format!("Verify final report: {goal}"),
            format!(
                "Verify the final report against every acceptance criterion, confirm sources and calculations are traceable and attach objective verification evidence: {goal}"
            ),
            "low",
            5,
            "review",
            vec!["review".into()],
        ),
    ]
}

fn plan_mode_software(goal: &str, acceptance: &[Value]) -> Vec<PlannedTask> {
    let mut description = format!("Implement the goal: {goal}");
    if !acceptance.is_empty() {
        description.push_str("\n\nAcceptance criteria:");
        for criterion in acceptance {
            if let Some(text) = criterion.get("text").and_then(Value::as_str) {
                description.push_str(&format!("\n- {text}"));
            }
        }
    }
    vec![
        PlannedTask {
            ref_id: "implement".into(),
            title: format!("Implement: {goal}"),
            description: description.clone(),
            risk: "medium".into(),
            priority: 10,
            max_attempts: None,
            required_capabilities: vec!["code".into()],
            required_dirs: Vec::new(),
            required_tools: Vec::new(),
            acceptance: Vec::new(),
            depends_on: Vec::new(),
        },
        PlannedTask {
            ref_id: "verify".into(),
            title: format!("Verify: {goal}"),
            description: format!(
                "Add and run automated verification for the goal, then attach command/test evidence: {goal}"
            ),
            risk: "low".into(),
            priority: 5,
            max_attempts: None,
            required_capabilities: vec!["test".into()],
            required_dirs: Vec::new(),
            required_tools: Vec::new(),
            acceptance: Vec::new(),
            depends_on: vec!["implement".into()],
        },
    ]
}

fn parse_plan_tasks(
    tasks: Option<&Value>,
    goal: &str,
    acceptance: &[Value],
    default_mode: PlanMode,
) -> Result<(Vec<PlannedTask>, &'static str), RpcError> {
    let Some(tasks) = tasks else {
        return Ok((
            plan_for_mode(default_mode, goal, acceptance),
            default_mode.as_str(),
        ));
    };
    let items = tasks
        .as_array()
        .ok_or_else(|| invalid("tasks must be an array"))?;
    if items.is_empty() {
        return Err(invalid("tasks must contain at least one task"));
    }
    let mut specs = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let object = item
            .as_object()
            .ok_or_else(|| invalid("plan tasks must be objects"))?;
        let title = object
            .get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| invalid("plan task requires non-empty title"))?
            .to_string();
        let ref_id = object
            .get("ref")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("task{}", index + 1));
        if specs.iter().any(|spec: &PlannedTask| spec.ref_id == ref_id) {
            return Err(invalid(format!("duplicate plan task ref {ref_id:?}")));
        }
        let risk = match object.get("risk").and_then(Value::as_str).unwrap_or("low") {
            "low" => "low",
            "medium" => "medium",
            "high" => "high",
            other => return Err(invalid(format!("unknown risk {other:?}"))),
        };
        let priority = object.get("priority").and_then(Value::as_i64).unwrap_or(0);
        let max_attempts = match object.get("maxAttempts") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_i64()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| invalid("maxAttempts must be a positive integer"))?,
            ),
        };
        let required_capabilities =
            string_list(object.get("requiredCapabilities"), "requiredCapabilities")?;
        let required_dirs = string_list(object.get("requiredDirs"), "requiredDirs")?;
        let required_tools = string_list(object.get("requiredTools"), "requiredTools")?;
        let acceptance = match object.get("acceptance") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items.clone(),
            Some(_) => return Err(invalid("acceptance must be an array")),
        };
        let depends_on = string_list(object.get("dependsOn"), "dependsOn")?;
        specs.push(PlannedTask {
            ref_id,
            title,
            description: object
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            risk: risk.to_string(),
            priority,
            max_attempts,
            required_capabilities,
            required_dirs,
            required_tools,
            acceptance,
            depends_on,
        });
    }
    Ok((specs, "explicit"))
}

fn plan_and_insert_tasks(
    tx: &Transaction<'_>,
    swarm_id: &str,
    goal: &str,
    acceptance: &[Value],
    tasks: Option<&Value>,
    default_mode: PlanMode,
    now_ms: i64,
) -> Result<(Vec<Value>, Vec<NewEvent>, &'static str), RpcError> {
    let (_state, _budget, _spent, _max_members, _max_conc, swarm_max_attempts) =
        swarm_state(tx, swarm_id)?;
    let (specs, mode) = parse_plan_tasks(tasks, goal, acceptance, default_mode)?;
    let mut ref_to_id: HashMap<String, String> = HashMap::new();
    let mut created: Vec<(String, PlannedTask)> = Vec::new();
    for spec in specs {
        if let Some(max) = spec.max_attempts {
            if max > swarm_max_attempts {
                return Err(invalid("task maxAttempts cannot exceed swarm maxAttempts"));
            }
        }
        let id = format!("t-{}", uuid_v4());
        ref_to_id.insert(spec.ref_id.clone(), id.clone());
        tx.execute(
            "INSERT INTO tasks(id,swarm_id,title,description,status,priority,risk,attempt,max_attempts,\
             acceptance_json,required_capabilities_json,required_dirs_json,required_tools_json,created_at_ms,updated_at_ms) \
             VALUES(?1,?2,?3,?4,'pending',?5,?6,0,?7,?8,?9,?10,?11,?12,?12)",
            params![
                id,
                swarm_id,
                spec.title,
                spec.description,
                spec.priority,
                spec.risk,
                spec.max_attempts,
                serde_json::to_string(&spec.acceptance)
                    .map_err(|e| invalid(format!("serialize acceptance: {e}")))?,
                json_array(&spec.required_capabilities),
                json_array(&spec.required_dirs),
                json_array(&spec.required_tools),
                now_ms
            ],
        )
        .map_err(tx_err)?;
        if default_mode != PlanMode::Software {
            tx.execute(
                "UPDATE tasks SET workspace_kind='general' WHERE id=?1",
                [&id],
            )
            .map_err(tx_err)?;
        }
        created.push((id, spec));
    }
    let mut events = Vec::new();
    let mut summary = Vec::new();
    for (id, spec) in &created {
        let mut resolved_deps = Vec::new();
        for dep in &spec.depends_on {
            let dep_id = if let Some(mapped) = ref_to_id.get(dep) {
                mapped.clone()
            } else {
                let exists: i64 = tx
                    .query_row(
                        "SELECT COUNT(*) FROM tasks WHERE id=?1 AND swarm_id=?2",
                        params![dep, swarm_id],
                        |r| r.get(0),
                    )
                    .map_err(internal)?;
                if exists == 0 {
                    return Err(not_found(format!(
                        "dependency ref {dep:?} not found in plan or swarm"
                    )));
                }
                dep.clone()
            };
            if dep_id == *id {
                return Err(invalid("task cannot depend on itself"));
            }
            let already: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM task_dependencies WHERE task_id=?1 AND depends_on_task_id=?2",
                    params![id, dep_id],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if already == 0 {
                tx.execute(
                    "INSERT INTO task_dependencies(task_id,depends_on_task_id) VALUES(?1,?2)",
                    params![id, dep_id],
                )
                .map_err(tx_err)?;
            }
            resolved_deps.push(dep_id);
        }
        events.push(NewEvent::new(
            "task.created",
            json!({
                "taskId": id,
                "swarmId": swarm_id,
                "title": spec.title,
                "risk": spec.risk,
                "priority": spec.priority,
                "dependsOn": resolved_deps,
                "requiredCapabilities": spec.required_capabilities,
                "maxAttempts": spec.max_attempts,
                "planned": true,
            }),
        ));
        summary.push(json!({
            "taskId": id,
            "ref": spec.ref_id,
            "title": spec.title,
            "risk": spec.risk,
            "dependsOn": resolved_deps,
        }));
    }
    // Planning happens before scheduling, so dependent tasks stay pending while roots become ready.
    schedule_swarm(tx, swarm_id, now_ms, &mut events)?;
    events.push(NewEvent::new(
        "swarm.planned",
        json!({
            "swarmId": swarm_id,
            "mode": mode,
            "taskIds": created.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
            "goal": goal,
        }),
    ));
    Ok((summary, events, mode))
}

fn plan_swarm(
    tx: &Transaction<'_>,
    root: &crate::paths::SwarmRoot,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let row: Option<(
        String,
        String,
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
    )> = tx
        .query_row(
            "SELECT state,goal,acceptance_json,template_id,template_version,project_root \
             FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(internal)?;
    let Some((state, goal, acceptance_json, template_id, template_version, project_root)) = row
    else {
        return Err(not_found("swarm not found"));
    };
    if !matches!(state.as_str(), "running" | "created") {
        return Err(conflict(format!("swarm is {state}")));
    }
    let requested_mode = opt_str(object, "mode").map(PlanMode::parse).transpose()?;
    if requested_mode.is_some() && object.get("tasks").is_some() {
        return Err(invalid(
            "swarm.plan mode cannot be combined with explicit tasks",
        ));
    }
    let template = match template_id.as_deref() {
        Some(id) => {
            let catalog =
                crate::templates::load_catalog(root, project_root.as_deref()).map_err(invalid)?;
            crate::templates::get_template_from(&catalog, id, template_version)
        }
        None => None,
    };
    let default_mode = requested_mode.unwrap_or_else(|| PlanMode::from_template(template.as_ref()));
    let acceptance: Vec<Value> = serde_json::from_str(&acceptance_json).unwrap_or_default();
    let (tasks, events, mode) = plan_and_insert_tasks(
        tx,
        swarm_id,
        &goal,
        &acceptance,
        object.get("tasks"),
        default_mode,
        now_ms,
    )?;
    Ok((
        json!({ "swarmId": swarm_id, "mode": mode, "tasks": tasks }),
        events,
    ))
}

fn create_task(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let (state, _budget, _spent, _max_members, _max_conc, swarm_max_attempts) =
        swarm_state(tx, swarm_id)?;
    if !matches!(state.as_str(), "running" | "created") {
        return Err(conflict(format!("swarm is {state}")));
    }
    if has_non_running_ancestor(tx, swarm_id)? {
        return Err(conflict("a parent or ancestor swarm is paused or terminal"));
    }
    if let Some(reason) = delegation_block_reason(tx, swarm_id, now_ms)? {
        return Err(conflict(reason));
    }
    let title = req_str(object, "title")?;
    let description = opt_str(object, "description").unwrap_or("");
    let risk = match opt_str(object, "risk").unwrap_or("low") {
        "low" => "low",
        "medium" => "medium",
        "high" => "high",
        other => return Err(invalid(format!("unknown risk {other:?}"))),
    };
    let max_attempts = match object.get("maxAttempts") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let n = value
                .as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(|| invalid("maxAttempts must be a positive integer"))?;
            if n > swarm_max_attempts {
                return Err(invalid("task maxAttempts cannot exceed swarm maxAttempts"));
            }
            Some(n)
        }
    };
    let priority = opt_i64(object, "priority", 0)?;
    let required_caps = string_list(object.get("requiredCapabilities"), "requiredCapabilities")?;
    let required_dirs = string_list(object.get("requiredDirs"), "requiredDirs")?;
    let required_tools = string_list(object.get("requiredTools"), "requiredTools")?;
    let interactive = object
        .get("interactive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let task_budget_cny = opt_f64(object, "budgetCny", 0.0)?;
    // 039 local resource demand for this task (CPU cores, RAM MB, GPU count).
    // Defaults keep every existing caller compatible: 1 core, no memory/GPU
    // quota consumed unless requested.
    let task_cpu = opt_i64(object, "cpu", 1)?;
    let task_memory_mb = opt_i64(object, "memoryMb", 0)?;
    let task_gpu = opt_i64(object, "gpu", 0)?;
    if task_cpu < 1
        || [task_cpu, task_memory_mb, task_gpu]
            .iter()
            .any(|n| !(0..=i32::MAX as i64).contains(n))
    {
        return Err(invalid(
            "cpu must be positive; cpu, memoryMb and gpu must fit nonnegative i32",
        ));
    }
    let task_acceptance = match object.get("acceptance") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(_) => return Err(invalid("acceptance must be an array")),
    };
    let id = format!("t-{}", uuid_v4());
    let acceptance_json = serde_json::to_string(&task_acceptance)
        .map_err(|e| invalid(format!("serialize acceptance: {e}")))?;
    tx.execute(
        "INSERT INTO tasks(id,swarm_id,title,description,status,priority,risk,attempt,max_attempts,\
         acceptance_json,required_capabilities_json,required_dirs_json,required_tools_json,budget_cny,spent_cny,cpu,memory_mb,gpu,created_at_ms,updated_at_ms,interactive) \
         VALUES(?1,?2,?3,?4,'pending',?5,?6,0,?7,?8,?9,?10,?11,?12,0,?13,?14,?15,?16,?16,?17)",
        params![
            id,
            swarm_id,
            title,
            description,
            priority,
            risk,
            max_attempts,
            acceptance_json,
            json_array(&required_caps),
            json_array(&required_dirs),
            json_array(&required_tools),
            task_budget_cny,
            task_cpu,
            task_memory_mb,
            task_gpu,
            now_ms,
            if interactive { 1 } else { 0 }
        ],
    )
    .map_err(tx_err)?;
    let depends_on = string_list(object.get("dependsOn"), "dependsOn")?;
    for dep in &depends_on {
        if dep == &id {
            return Err(invalid("task cannot depend on itself"));
        }
        let exists: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM tasks WHERE id=?1 AND swarm_id=?2",
                params![dep, swarm_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if exists == 0 {
            return Err(not_found(format!(
                "dependency task {dep} not found in swarm"
            )));
        }
        tx.execute(
            "INSERT INTO task_dependencies(task_id,depends_on_task_id) VALUES(?1,?2)",
            params![id, dep],
        )
        .map_err(tx_err)?;
    }
    let mut events = vec![NewEvent::new(
        "task.created",
        json!({
            "taskId": id,
            "swarmId": swarm_id,
            "title": title,
            "risk": risk,
            "priority": priority,
            "dependsOn": depends_on,
            "requiredCapabilities": required_caps,
            "maxAttempts": max_attempts,
            "budgetCny": task_budget_cny,
            "cpu": task_cpu,
            "memoryMb": task_memory_mb,
            "gpu": task_gpu,
        }),
    )];
    schedule_swarm(tx, swarm_id, now_ms, &mut events)?;
    Ok((
        json!({ "taskId": id, "status": "pending", "dependsOn": depends_on }),
        events,
    ))
}

fn create_member_session(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let member_id = req_str(object, "memberId")?;
    let member_status: Option<String> = tx
        .query_row(
            "SELECT status FROM swarm_members WHERE id=?1 AND swarm_id=?2",
            params![member_id, swarm_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let Some(member_status) = member_status else {
        return Err(not_found("member not found in swarm"));
    };
    if member_status == "stopped" {
        return Err(conflict("cannot create a session for a stopped member"));
    }
    let ttl_ms = opt_i64(object, "ttlMs", 3_600_000)?;
    if !(1_000..=86_400_000).contains(&ttl_ms) {
        return Err(invalid("ttlMs must be in 1000..=86400000"));
    }
    let token = format!(
        "mst_{}{}",
        uuid_v4().replace('-', ""),
        uuid_v4().replace('-', "")
    );
    let token_hash = crate::objects::sha256_hex(token.as_bytes());
    let session_id = format!("ms-{}", uuid_v4());
    let expires_at_ms = now_ms + ttl_ms;
    tx.execute(
        "INSERT INTO member_sessions(id,swarm_id,member_id,token_hash,status,created_at_ms,expires_at_ms) \
         VALUES(?1,?2,?3,?4,'active',?5,?6)",
        params![session_id, swarm_id, member_id, token_hash, now_ms, expires_at_ms],
    )
    .map_err(tx_err)?;
    let events = vec![NewEvent::new(
        "member.session_created",
        json!({
            "sessionId": session_id,
            "swarmId": swarm_id,
            "memberId": member_id,
            "expiresAtMs": expires_at_ms,
            "createdAtMs": now_ms,
        }),
    )];
    Ok((
        json!({
            "sessionId": session_id,
            "token": token,
            "swarmId": swarm_id,
            "memberId": member_id,
            "expiresAtMs": expires_at_ms,
        }),
        events,
    ))
}

fn revoke_member_session(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let session_id = req_str(object, "sessionId")?;
    let row: Option<(String, String, String)> = tx
        .query_row(
            "SELECT swarm_id,member_id,status FROM member_sessions WHERE id=?1",
            params![session_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((swarm_id, member_id, status)) = row else {
        return Err(not_found("member session not found"));
    };
    if status == "revoked" {
        return Ok((
            json!({"sessionId": session_id, "status": "revoked", "changed": false}),
            Vec::new(),
        ));
    }
    tx.execute(
        "UPDATE member_sessions SET status='revoked',revoked_at_ms=?1 WHERE id=?2",
        params![now_ms, session_id],
    )
    .map_err(tx_err)?;
    Ok((
        json!({"sessionId": session_id, "status": "revoked", "changed": true}),
        vec![NewEvent::new(
            "member.session_revoked",
            json!({
                "sessionId": session_id,
                "swarmId": swarm_id,
                "memberId": member_id,
                "revokedAtMs": now_ms,
            }),
        )],
    ))
}

fn list_member_sessions(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = opt_str(object, "swarmId");
    let member_id = opt_str(object, "memberId");
    let now = crate::util::now_ms();
    let mut clauses = vec!["1=1".to_string()];
    let mut binds: Vec<String> = Vec::new();
    if let Some(swarm_id) = swarm_id {
        clauses.push("swarm_id = ?".into());
        binds.push(swarm_id.to_string());
    }
    if let Some(member_id) = member_id {
        clauses.push("member_id = ?".into());
        binds.push(member_id.to_string());
    }
    let sql = format!(
        "SELECT id,swarm_id,member_id,status,created_at_ms,expires_at_ms,revoked_at_ms \
         FROM member_sessions WHERE {} ORDER BY created_at_ms ASC, id ASC",
        clauses.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql).map_err(internal)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(binds.iter()), |r| {
            let status: String = r.get(3)?;
            let expires_at_ms: i64 = r.get(5)?;
            let effective = if status == "active" && expires_at_ms <= now {
                "expired"
            } else {
                status.as_str()
            };
            Ok(json!({
                "sessionId": r.get::<_, String>(0)?,
                "swarmId": r.get::<_, String>(1)?,
                "memberId": r.get::<_, String>(2)?,
                "status": effective,
                "createdAtMs": r.get::<_, i64>(4)?,
                "expiresAtMs": expires_at_ms,
                "revokedAtMs": r.get::<_, Option<i64>>(6)?,
            }))
        })
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    Ok(json!({ "sessions": rows }))
}

fn ensure_lease_owner(
    tx: &Transaction<'_>,
    lease_id: &str,
    member_id: &str,
) -> Result<(), RpcError> {
    let owner: Option<String> = tx
        .query_row(
            "SELECT member_id FROM task_leases WHERE lease_id=?1",
            params![lease_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    match owner {
        None => Err(not_found("lease not found")),
        Some(owner) if owner != member_id => Err(RpcError::new(
            ErrorCode::Forbidden,
            "member session does not own this lease",
        )),
        Some(_) => Ok(()),
    }
}

/// Single audited entry point for member-scoped Agent tool calls. The caller identity comes
/// exclusively from a scoped member session token; params cannot impersonate another member.
fn agent_call(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let token = object
        .get("memberSessionToken")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::Forbidden,
                "memberSessionToken is required for agent tool calls",
            )
        })?;
    let swarm_id = req_str(object, "swarmId")?;
    let member_id = req_str(object, "memberId")?;
    let action = req_str(object, "action")?;
    let token_hash = crate::objects::sha256_hex(token.as_bytes());
    let session: Option<(String, i64, String)> = tx
        .query_row(
            "SELECT s.id,s.expires_at_ms,m.status FROM member_sessions s \
             JOIN swarm_members m ON m.id=s.member_id AND m.swarm_id=s.swarm_id \
             WHERE s.token_hash=?1 AND s.swarm_id=?2 AND s.member_id=?3 AND s.status='active'",
            params![token_hash, swarm_id, member_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((session_id, expires_at_ms, member_status)) = session else {
        return Err(RpcError::new(
            ErrorCode::Forbidden,
            "invalid or revoked member session token for this member/swarm",
        ));
    };
    if expires_at_ms <= now_ms {
        return Err(RpcError::new(
            ErrorCode::Forbidden,
            "member session has expired",
        ));
    }
    if member_status == "stopped" {
        return Err(RpcError::new(ErrorCode::Forbidden, "member is stopped"));
    }
    let inner = match object.get("params") {
        None | Some(Value::Null) => serde_json::Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err(invalid("params must be an object")),
    };
    let copy = |keys: &[&str]| -> serde_json::Map<String, Value> {
        let mut out = serde_json::Map::new();
        for key in keys {
            if let Some(value) = inner.get(*key) {
                out.insert((*key).to_string(), value.clone());
            }
        }
        out
    };
    let (value, mut events) = match action {
        "share_context" | "report_blocker" | "report_risk" | "propose_task" | "propose_split"
        | "request_help" | "request_takeover" | "request_release" | "missing_acceptance" => {
            let mut p = copy(&[
                "taskId",
                "relatedTaskIds",
                "payload",
                "priority",
                "idempotencyKey",
            ]);
            p.insert("swarmId".into(), json!(swarm_id));
            p.insert("proposerMemberId".into(), json!(member_id));
            p.insert("kind".into(), json!(action));
            create_proposal(tx, &Value::Object(p), now_ms)?
        }
        "send_message" => {
            let mut p = copy(&[
                "taskId",
                "recipientMemberId",
                "groupName",
                "intent",
                "correlationId",
                "payload",
                "priority",
                "idempotencyKey",
                "expiresAtMs",
            ]);
            p.insert("swarmId".into(), json!(swarm_id));
            p.insert("senderMemberId".into(), json!(member_id));
            send_message(tx, &Value::Object(p), now_ms)?
        }
        "task_progress" => {
            let p = copy(&["leaseId", "fencingToken", "stage", "message"]);
            let lease_id = req_str(&p, "leaseId")?;
            ensure_lease_owner(tx, lease_id, member_id)?;
            task_progress(tx, &Value::Object(p), now_ms)?
        }
        "deliverable_add" => {
            let p = inner.clone();
            let lease_id = req_str(&p, "leaseId")?;
            ensure_lease_owner(tx, lease_id, member_id)?;
            add_deliverable(tx, &Value::Object(p), now_ms)?
        }
        "task_complete" => {
            let p = copy(&["leaseId", "fencingToken"]);
            let lease_id = req_str(&p, "leaseId")?;
            ensure_lease_owner(tx, lease_id, member_id)?;
            complete_task(tx, &Value::Object(p), now_ms)?
        }
        "task_fail" => {
            let p = copy(&["leaseId", "fencingToken", "reason"]);
            let lease_id = req_str(&p, "leaseId")?;
            ensure_lease_owner(tx, lease_id, member_id)?;
            fail_task(tx, &Value::Object(p), now_ms)?
        }
        "pause_ack" => {
            let p = copy(&["leaseId", "fencingToken", "note"]);
            let lease_id = req_str(&p, "leaseId")?;
            ensure_lease_owner(tx, lease_id, member_id)?;
            pause_ack(tx, &Value::Object(p), now_ms)?
        }
        "acceptance_evaluate" => {
            let mut p = copy(&["criterionId", "status", "evidence"]);
            p.insert("swarmId".into(), json!(swarm_id));
            p.insert("evaluatedBy".into(), json!(member_id));
            evaluate_acceptance(tx, &Value::Object(p), now_ms, true)?
        }
        other => {
            return Err(RpcError::new(
                ErrorCode::Forbidden,
                format!("agent action {other:?} is not allowed"),
            ));
        }
    };
    events.push(NewEvent::new(
        "agent.called",
        json!({
            "swarmId": swarm_id,
            "memberId": member_id,
            "sessionId": session_id,
            "action": action,
            "allowed": true,
            "atMs": now_ms,
        }),
    ));
    Ok((
        json!({
            "allowed": true,
            "action": action,
            "swarmId": swarm_id,
            "memberId": member_id,
            "result": value,
        }),
        events,
    ))
}

fn set_task_budget(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let task_id = req_str(object, "taskId")?;
    if object.get("budgetCny").is_none() {
        return Err(invalid("budgetCny is required"));
    }
    let budget = opt_f64(object, "budgetCny", -1.0)?;
    let row: Option<(String, String, f64, f64)> = tx
        .query_row(
            "SELECT swarm_id,status,budget_cny,spent_cny FROM tasks WHERE id=?1",
            params![task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((swarm_id, status, old_budget, spent)) = row else {
        return Err(not_found("task not found"));
    };
    if budget < spent {
        return Err(conflict("new task budget is below already-spent amount"));
    }
    tx.execute(
        "UPDATE tasks SET budget_cny=?1, updated_at_ms=?2 WHERE id=?3",
        params![budget, now_ms, task_id],
    )
    .map_err(tx_err)?;
    let reason = opt_str(object, "reason").unwrap_or("");
    let mut events = vec![NewEvent::new(
        "task.budget_changed",
        json!({
            "swarmId": swarm_id,
            "taskId": task_id,
            "beforeCny": old_budget,
            "afterCny": budget,
            "spentCny": spent,
            "changedBy": opt_str(object, "changedBy").unwrap_or("user"),
            "reason": reason,
        }),
    )];
    let mut resumed = false;
    if status == "paused" && budget > spent && !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_interrupts WHERE task_id=?1)", [task_id], |r|r.get::<_,bool>(0),
    ).map_err(internal)? {
        let (swarm_state, _budget, _spent, _max_members, _max_concurrency, _max_attempts) =
            swarm_state(tx, &swarm_id)?;
        if matches!(swarm_state.as_str(), "running" | "created")
            && !has_non_running_ancestor(tx, &swarm_id)?
        {
            tx.execute(
                "UPDATE tasks SET status='pending', assignee_member_id=NULL, lease_id=NULL, \
                 updated_at_ms=?1 WHERE id=?2",
                params![now_ms, task_id],
            )
            .map_err(tx_err)?;
            resumed = true;
            schedule_swarm(tx, &swarm_id, now_ms, &mut events)?;
        }
    }
    Ok((
        json!({
            "taskId": task_id,
            "swarmId": swarm_id,
            "budgetCny": budget,
            "spentCny": spent,
            "remainingCny": if budget > 0.0 { (budget - spent).max(0.0) } else { -1.0 },
            "resumed": resumed,
        }),
        events,
    ))
}

fn task_ready(tx: &Connection, task_id: &str) -> Result<bool, RpcError> {
    let unsatisfied: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_dependencies d JOIN tasks t ON t.id=d.depends_on_task_id \
             WHERE d.task_id=?1 AND (t.status != 'completed' OR EXISTS( \
               SELECT 1 FROM integration_queue q \
               WHERE q.task_id=d.depends_on_task_id AND q.status IN ('queued','integrating') \
             ))",
            params![task_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    Ok(unsatisfied == 0)
}

/// Automatic Runtime dispatch: schedules dependency-satisfied tasks onto idle,
/// capable, budget-eligible members within concurrency and attempt limits.
pub(crate) fn schedule_swarm(
    tx: &Transaction<'_>,
    swarm_id: &str,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<(), RpcError> {
    schedule_swarm_impl(tx, swarm_id, now_ms, events, true)
}

/// Fair-share scheduler entry point: dispatches within the runtime-wide capacity while callers
/// rely on [`schedule_swarm_fair`] (invoked in fairness order across Swarms) to fill slots.
pub(crate) fn schedule_swarm_fair(
    tx: &Transaction<'_>,
    swarm_id: &str,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<(), RpcError> {
    schedule_swarm_impl(tx, swarm_id, now_ms, events, false)
}

// A generated role is not an executor. Keep explicit/manual RPC teams compatible,
// but never burn a project template's retries before a local worker checks in.
fn software_project(tx: &Transaction<'_>, swarm_id: &str) -> Result<bool, RpcError> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM swarms WHERE id=?1 AND template_id='software-delivery' AND project_root IS NOT NULL)",
        params![swarm_id], |r| r.get(0),
    ).map_err(internal)
}

fn schedule_swarm_impl(
    tx: &Transaction<'_>,
    swarm_id: &str,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
    fair_mode: bool,
) -> Result<(), RpcError> {
    let needs_worker = software_project(tx, swarm_id)?;
    let (state, budget_cny, spent_cny, _max_members, max_concurrency, swarm_max_attempts) =
        swarm_state(tx, swarm_id)?;
    if !matches!(state.as_str(), "running" | "created") {
        return Ok(());
    }
    if has_non_running_ancestor(tx, swarm_id)? {
        return Ok(());
    }
    if delegation_block_reason(tx, swarm_id, now_ms)?.is_some() {
        return Ok(());
    }
    if budget_cny > 0.0 && spent_cny >= budget_cny {
        events.push(NewEvent::new(
            "swarm.budget_exhausted",
            json!({ "swarmId": swarm_id, "spentCny": spent_cny, "budgetCny": budget_cny }),
        ));
        return Ok(());
    }
    let active_leases: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let mut available_slots = (max_concurrency - active_leases).max(0);
    let global_limit: i64 = tx
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM runtime_meta WHERE key='global_max_concurrency'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .unwrap_or(0);
    let global_active: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE status='active'",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let mut global_capacity_blocked = global_limit > 0 && global_active >= global_limit;
    if global_limit > 0 {
        if fair_mode {
            // Global capacity is filled only by the fair-share scheduler pass across Swarms.
            available_slots = 0;
            global_capacity_blocked = true;
        } else {
            available_slots = available_slots.min((global_limit - global_active).max(0));
        }
    }
    // 039 local resource ledger: CPU/RAM/GPU quotas are reserved by the active
    // leases this pass grants and checked against each task's demand before
    // dispatch. 0 quotas are unlimited, so hosts without configuration keep
    // the previous behavior exactly.
    let mut local_dimensions = local_resource_dimensions(tx)?;

    let collected: Vec<(
        String,
        String,
        String,
        String,
        Option<i64>,
        i64,
        i64,
        String,
        f64,
        f64,
        i64,
        i64,
        i64,
    )> = {
        let mut stmt = tx
            .prepare(
                "SELECT id,title,description,risk,max_attempts,attempt,priority,status,budget_cny,spent_cny,cpu,memory_mb,gpu FROM tasks \
                     WHERE swarm_id=?1 AND status IN ('pending','ready','rework') \
                     AND NOT EXISTS (SELECT 1 FROM task_writers w \
                       WHERE w.task_id=tasks.id AND w.ended_at_ms IS NULL) \
                     ORDER BY interactive DESC, priority DESC, created_at_ms ASC, id ASC",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![swarm_id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                ))
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    let task_rows = collected;

    for (
        task_id,
        _title,
        _description,
        _risk,
        task_max_attempts,
        attempt,
        _priority,
        current_status,
        task_budget,
        task_spent,
        task_cpu,
        task_memory_mb,
        task_gpu,
    ) in task_rows
    {
        if !task_ready(tx, &task_id)? {
            tx.execute(
                "UPDATE tasks SET status='pending', updated_at_ms=?1 WHERE id=?2 AND status IN ('ready','rework')",
                params![now_ms, task_id],
            )
            .map_err(tx_err)?;
            continue;
        }
        if task_budget > 0.0 && task_spent >= task_budget - 1e-9 {
            tx.execute(
                "UPDATE tasks SET status='paused', updated_at_ms=?1 WHERE id=?2",
                params![now_ms, task_id],
            )
            .map_err(tx_err)?;
            events.push(NewEvent::new(
                "task.budget_exhausted",
                json!({
                    "swarmId": swarm_id,
                    "taskId": task_id,
                    "spentCny": task_spent,
                    "budgetCny": task_budget,
                    "paused": true,
                }),
            ));
            continue;
        }
        // A continuation must pass normal admission on the original member.
        let continuation: Option<(String, bool)> = tx.query_row(
            "SELECT l.member_id,i.resume AND l.status!='active' AND l.attempt=?2
             FROM task_interrupts i JOIN task_leases l ON l.lease_id=i.lease_id WHERE i.task_id=?1",
            params![task_id, attempt], |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional().map_err(internal)?;
        if matches!(continuation, Some((_, false))) {
            continue;
        }
        let max_attempts = task_max_attempts.unwrap_or(swarm_max_attempts);
        if attempt >= max_attempts && continuation.is_none() {
            tx.execute(
                "UPDATE tasks SET status='paused', updated_at_ms=?1 WHERE id=?2",
                params![now_ms, task_id],
            )
            .map_err(tx_err)?;
            events.push(NewEvent::new(
                "task.attempts_exhausted",
                json!({ "swarmId": swarm_id, "taskId": task_id, "attempts": attempt, "maxAttempts": max_attempts }),
            ));
            continue;
        }
        if available_slots <= 0 {
            tx.execute(
                "UPDATE tasks SET status='ready', updated_at_ms=?1 WHERE id=?2",
                params![now_ms, task_id],
            )
            .map_err(tx_err)?;
            if current_status != "ready" {
                events.push(NewEvent::new(
                    "task.dispatch_waiting",
                    json!({
                        "swarmId": swarm_id,
                        "taskId": task_id,
                        "reason": if global_capacity_blocked {
                            "global concurrency limit"
                        } else {
                            "swarm concurrency limit"
                        },
                        "globalMaxConcurrency": global_limit,
                        "globalActiveLeases": global_active,
                    }),
                ));
            }
            continue;
        }
        // Local CPU/RAM/GPU quota admission (039): queue instead of overcommitting
        // the machine when the task's demand does not fit the remaining quota.
        let local_demand = [
            ("local_cpu_quota", task_cpu),
            ("local_memory_mb_quota", task_memory_mb),
            ("local_gpu_quota", task_gpu),
        ];
        let blocking: Vec<&str> = local_demand
            .iter()
            .filter(|(key, demand)| {
                local_dimensions
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, dim)| !dim.fits(*demand))
                    .unwrap_or(false)
            })
            .map(|(key, _)| *key)
            .collect();
        if !blocking.is_empty() {
            tx.execute(
                "UPDATE tasks SET status='ready', updated_at_ms=?1 WHERE id=?2",
                params![now_ms, task_id],
            )
            .map_err(tx_err)?;
            if current_status != "ready" {
                let quota_json = json!({
                    "localCpuQuota": local_dimensions[0].1.quota,
                    "localCpuReserved": local_dimensions[0].1.reserved,
                    "localMemoryMbQuota": local_dimensions[1].1.quota,
                    "localMemoryMbReserved": local_dimensions[1].1.reserved,
                    "localGpuQuota": local_dimensions[2].1.quota,
                    "localGpuReserved": local_dimensions[2].1.reserved,
                    "taskCpu": task_cpu,
                    "taskMemoryMb": task_memory_mb,
                    "taskGpu": task_gpu,
                });
                events.push(NewEvent::new(
                    "task.dispatch_waiting",
                    json!({
                        "swarmId": swarm_id,
                        "taskId": task_id,
                        "reason": "local resource quota exhausted",
                        "blockedResources": blocking,
                        "quotas": quota_json,
                        "policy": "task queues until active leases release enough of the limiting resource; no quota is exceeded",
                    }),
                ));
                events.push(NewEvent::new(
                    "resource.pressure",
                    json!({
                        "scope": "task",
                        "swarmId": swarm_id,
                        "taskId": task_id,
                        "reason": "task_demand_exceeds_remaining_quota",
                        "blockedResources": blocking,
                        "policy": "queued; existing leases finish and release their reservation automatically",
                    }),
                ));
            }
            continue;
        }
        let (required_caps, required_dirs, required_tools): (
            Vec<String>,
            Vec<String>,
            Vec<String>,
        ) = {
            let raw: (String, String, String) = tx
                .query_row(
                    "SELECT required_capabilities_json,required_dirs_json,required_tools_json FROM tasks WHERE id=?1",
                    params![task_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(internal)?;
            (
                serde_json::from_str(&raw.0).unwrap_or_default(),
                serde_json::from_str(&raw.1).unwrap_or_default(),
                serde_json::from_str(&raw.2).unwrap_or_default(),
            )
        };
        fn dir_allowed(allowed: &[String], required: &str) -> bool {
            allowed.iter().any(|entry| {
                let entry = entry.trim_end_matches('/');
                entry == "*"
                    || entry == required
                    || (!entry.is_empty() && required.starts_with(&format!("{entry}/")))
            })
        }
        // Eligible: idle member with required capabilities/directory-tool grants and remaining budget.
        let members_collected: Vec<(
            String,
            String,
            String,
            f64,
            f64,
            Option<String>,
            String,
            String,
        )> = {
            let mut stmt = tx
                .prepare(
                    "SELECT id,capabilities_json,role,budget_cny,spent_cny,model,allowed_dirs_json,allowed_tools_json FROM swarm_members \
                     WHERE swarm_id=?1 AND status='idle' AND node_id IS NULL \
                     AND (NOT ?2 OR kind!='ephemeral' OR last_heartbeat_ms>=?3) ORDER BY created_at_ms ASC, id ASC",
                )
                .map_err(internal)?;
            let rows = stmt
                .query_map(params![swarm_id, needs_worker, now_ms.saturating_sub(5000)], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                })
                .map_err(internal)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(internal)?;
            rows
        };
        let members = members_collected;
        let chosen = members.into_iter().find(
            |(id, caps_json, role, member_budget, member_spent, _, dirs_json, tools_json)| {
                if role == "user" || continuation.as_ref().is_some_and(|(owner, _)| owner != id) {
                    return false;
                }
                if *member_budget > 0.0 && member_spent >= member_budget {
                    return false;
                }
                let caps: Vec<String> = serde_json::from_str(caps_json).unwrap_or_default();
                if !required_caps
                    .iter()
                    .all(|needed| caps.iter().any(|c| c == needed))
                {
                    return false;
                }
                let dirs: Vec<String> = serde_json::from_str(dirs_json).unwrap_or_default();
                if !required_dirs.iter().all(|dir| dir_allowed(&dirs, dir)) {
                    return false;
                }
                let tools: Vec<String> = serde_json::from_str(tools_json).unwrap_or_default();
                required_tools
                    .iter()
                    .all(|tool| tools.iter().any(|t| t == tool || t == "*"))
            },
        );
        let Some((member_id, _caps, _role, _mb, _ms, member_model, _dirs, _tools)) = chosen else {
            tx.execute(
                "UPDATE tasks SET status='ready', updated_at_ms=?1 WHERE id=?2",
                params![now_ms, task_id],
            )
            .map_err(tx_err)?;
            if current_status != "ready" {
                let all_capabilities: Vec<Vec<String>> = {
                    let mut stmt = tx
                        .prepare(
                            "SELECT capabilities_json FROM swarm_members \
                             WHERE swarm_id=?1 AND status != 'stopped'",
                        )
                        .map_err(internal)?;
                    let rows = stmt
                        .query_map(params![swarm_id], |r| r.get::<_, String>(0))
                        .map_err(internal)?
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(internal)?;
                    rows.into_iter()
                        .map(|raw| serde_json::from_str(&raw).unwrap_or_default())
                        .collect()
                };
                let missing: Vec<String> = required_caps
                    .iter()
                    .filter(|needed| {
                        !all_capabilities
                            .iter()
                            .any(|caps| caps.iter().any(|c| c == *needed || c == "*"))
                    })
                    .cloned()
                    .collect();
                let infeasible = !missing.is_empty();
                events.push(NewEvent::new(
                    "task.dispatch_waiting",
                    json!({
                        "swarmId": swarm_id,
                        "taskId": task_id,
                        "reason": if infeasible {
                            "missing_required_capabilities"
                        } else {
                            "no eligible member"
                        },
                        "infeasible": infeasible,
                        "missingCapabilities": missing,
                        "requiredCapabilities": required_caps,
                        "requiredDirs": required_dirs,
                        "requiredTools": required_tools,
                        "hint": if infeasible {
                            "grant the missing capabilities to a member or adjust the task; Runtime will not widen permissions implicitly"
                        } else {
                            if needs_worker {
                                "run tango-swarm-runtime swarm launch <swarmId> or check worker heartbeats, grants and budgets"
                            } else {
                                "wait for a capable idle member or adjust grants/budgets"
                            }
                        },
                    }),
                ));
                if infeasible {
                    events.push(NewEvent::new(
                        "task.infeasible",
                        json!({
                            "swarmId": swarm_id,
                            "taskId": task_id,
                            "reason": "missing_required_capabilities",
                            "missingCapabilities": required_caps
                                .iter()
                                .filter(|needed| {
                                    !all_capabilities.iter().any(|caps| {
                                        caps.iter().any(|c| c == *needed || c == "*")
                                    })
                                })
                                .cloned()
                                .collect::<Vec<String>>(),
                            "requiredCapabilities": required_caps,
                        }),
                    ));
                }
            }
            continue;
        };
        let new_attempt = if continuation.is_some() { attempt } else { attempt + 1 };
        let next_token: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(fencing_token),0)+1 FROM task_leases",
                [],
                |r| r.get(0),
            )
            .map_err(internal)?;
        let lease_id = format!("l-{}", uuid_v4());
        let expires_at_ms = now_ms + DEFAULT_LEASE_TTL_MS;
        tx.execute(
            "INSERT INTO task_leases(lease_id,task_id,swarm_id,member_id,attempt,fencing_token,\
             expires_at_ms,status,created_at_ms,last_progress_at_ms,runtime_epoch) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,'active',?8,?8,?9)",
            params![
                lease_id,
                task_id,
                swarm_id,
                member_id,
                new_attempt,
                next_token,
                expires_at_ms,
                now_ms,
                runtime_lease_epoch(tx)
            ],
        )
        .map_err(tx_err)?;
        if continuation.is_some() {
            let message: Option<String> = tx.query_row(
                "SELECT message_id FROM task_interrupts WHERE task_id=?1", [&task_id], |r| r.get(0),
            ).map_err(internal)?;
            tx.execute("DELETE FROM task_interrupts WHERE task_id=?1", [&task_id]).map_err(tx_err)?;
            events.push(NewEvent::new("task.resumed", json!({
                "swarmId":swarm_id,"taskId":task_id,"memberId":member_id,"leaseId":lease_id,
                "messageId":message,"attempt":attempt,"workspaceRetained":true
            })));
        } else {
            tx.execute(
                "INSERT INTO task_attempts(task_id,member_id,attempt,reason,model,started_at_ms) \
                 VALUES(?1,?2,?3,?4,?5,?6)",
                params![task_id, member_id, new_attempt,
                    if attempt == 0 { "initial" } else { "retry" }, member_model, now_ms],
            ).map_err(tx_err)?;
        }
        tx.execute(
            "UPDATE tasks SET status='assigned', assignee_member_id=?1, attempt=?2, lease_id=?3, \
             pause_requested_at_ms=NULL, updated_at_ms=?4 WHERE id=?5",
            params![member_id, new_attempt, lease_id, now_ms, task_id],
        )
        .map_err(tx_err)?;
        tx.execute(
            "UPDATE swarm_members SET status='busy', updated_at_ms=?1 WHERE id=?2",
            params![now_ms, member_id],
        )
        .map_err(tx_err)?;
        available_slots -= 1;
        // Reserve this task's demand against the local quotas so the next
        // iteration of the loop sees the reduced headroom (dynamic counting on
        // active leases; released automatically when the lease ends).
        for (_, dim) in local_dimensions.iter_mut() {
            let demand = match dim.meta_key {
                "local_cpu_quota" => task_cpu,
                "local_memory_mb_quota" => task_memory_mb,
                _ => task_gpu,
            };
            dim.reserved += demand;
        }
        events.push(NewEvent::new(
            "task.assigned",
            json!({
                "swarmId": swarm_id,
                "taskId": task_id,
                "memberId": member_id,
                "leaseId": lease_id,
                "fencingToken": next_token,
                "attempt": new_attempt,
                "expiresAtMs": expires_at_ms,
            }),
        ));
        events.push(NewEvent::new(
            "lease.granted",
            json!({
                "swarmId": swarm_id,
                "taskId": task_id,
                "leaseId": lease_id,
                "memberId": member_id,
                "fencingToken": next_token,
                "attempt": new_attempt,
                "expiresAtMs": expires_at_ms,
            }),
        ));
    }
    maybe_pause_exhausted_swarm(tx, swarm_id, now_ms, events)?;
    Ok(())
}

fn dispatch(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    swarm_state(tx, swarm_id)?;
    let mut events = Vec::new();
    schedule_swarm(tx, swarm_id, now_ms, &mut events)?;
    Ok((
        json!({ "swarmId": swarm_id, "dispatchedEvents": events.len() }),
        events,
    ))
}

pub(crate) fn runtime_lease_epoch(tx: &Transaction<'_>) -> i64 {
    tx.query_row(
        "SELECT CAST(value AS INTEGER) FROM runtime_meta WHERE key='lease_epoch'",
        [],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .ok()
    .flatten()
    .unwrap_or(0)
}

pub(crate) fn begin_upgrade_pauses(
    tx: &Transaction<'_>,
    now_ms: i64,
    grace_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<Vec<String>, RpcError> {
    let ids: Vec<String> = {
        let mut stmt = tx
            .prepare(
                "SELECT id FROM swarms WHERE state IN ('running','created') \
                 ORDER BY created_at_ms ASC, id ASC",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(internal)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(internal)?
    };
    let deadline = now_ms + grace_ms;
    for id in &ids {
        tx.execute(
            "UPDATE swarms SET state='pause_requested', \
             pause_requested_at_ms=COALESCE(pause_requested_at_ms,?1), \
             pause_deadline_at_ms=?2, updated_at_ms=?1 WHERE id=?3",
            params![now_ms, deadline, id],
        )
        .map_err(tx_err)?;
        let detail = json!({"pauseId":uuid_v4(),"requestedAtMs":now_ms,
            "requestedBy":"runtime","source":"upgrade","reason":"runtime_upgrade"});
        store_swarm_pause_detail(tx, id, &detail)?;
        let mut payload = json!({"swarmId":id,"revokedLeases":0,"cooperative":true,
            "graceMs":grace_ms,"deadlineAtMs":deadline});
        payload.as_object_mut().unwrap().extend(detail.as_object().unwrap().clone());
        events.push(NewEvent::new("swarm.pause_requested", payload));
    }
    Ok(ids)
}

pub(crate) fn cancel_upgrade_pauses(
    tx: &Transaction<'_>,
    swarm_ids: &[String],
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<(), RpcError> {
    for id in swarm_ids {
        tx.execute(
            "UPDATE swarms SET state='running', pause_requested_at_ms=NULL, \
             pause_deadline_at_ms=NULL, updated_at_ms=?1 WHERE id=?2 AND state='pause_requested'",
            params![now_ms, id],
        )
        .map_err(tx_err)?;
        tx.execute(
            "UPDATE swarm_members SET status='idle', updated_at_ms=?1 \
             WHERE swarm_id=?2 AND status='paused'",
            params![now_ms, id],
        )
        .map_err(tx_err)?;
        tx.execute(
            "UPDATE tasks SET status='pending', updated_at_ms=?1 \
             WHERE swarm_id=?2 AND status='paused'",
            params![now_ms, id],
        )
        .map_err(tx_err)?;
        clear_swarm_pause_detail(tx, id)?;
        events.push(NewEvent::new(
            "swarm.pause_cancelled",
            json!({"swarmId": id, "cancelledAtMs": now_ms, "reason": "upgrade_drain_timeout"}),
        ));
    }
    Ok(())
}

/// Startup epoch bump: revokes active leases granted by a previous Runtime
/// generation, resets affected active tasks for re-dispatch (or paused state in
/// paused swarms), and records diagnostics. Returns number of invalidated leases.
pub fn begin_runtime_lease_epoch(store: &mut Store, now_ms: i64) -> Result<usize, StoreError> {
    store.write_tx(Actor::runtime(), now_ms, |tx| {
        let old_epoch = runtime_lease_epoch(tx);
        let new_epoch = old_epoch + 1;
        tx.execute(
            "INSERT INTO runtime_meta(key,value) VALUES('lease_epoch',?1) \
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![new_epoch.to_string()],
        )?;
        struct Row {
            lease_id: String,
            task_id: String,
            swarm_id: String,
            member_id: String,
            fencing_token: i64,
        }
        let rows: Vec<Row> = {
            let mut stmt = tx.prepare(
                "SELECT lease_id,task_id,swarm_id,member_id,fencing_token \
                 FROM task_leases WHERE status='active' ORDER BY lease_id",
            )?;
            let mapped = stmt.query_map([], |r| {
                Ok(Row {
                    lease_id: r.get(0)?,
                    task_id: r.get(1)?,
                    swarm_id: r.get(2)?,
                    member_id: r.get(3)?,
                    fencing_token: r.get(4)?,
                })
            })?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };
        let mut events = Vec::new();
        let mut affected_swarms = std::collections::BTreeSet::new();
        for row in &rows {
            affected_swarms.insert(row.swarm_id.clone());
            tx.execute(
                "UPDATE task_leases SET status='revoked', ended_at_ms=?1 WHERE lease_id=?2",
                params![now_ms, row.lease_id],
            )?;
            let swarm_state: String = tx
                .query_row(
                    "SELECT state FROM swarms WHERE id=?1",
                    params![row.swarm_id],
                    |r| r.get(0),
                )
                .unwrap_or_else(|_| "running".to_string());
            let next_task_status = match swarm_state.as_str() {
                "paused" | "pause_requested" => "paused",
                "cancelled" => "cancelled",
                _ => "pending",
            };
            tx.execute(
                "UPDATE tasks SET status=?1, assignee_member_id=NULL, lease_id=NULL, \
                 updated_at_ms=?2 WHERE id=?3 AND status IN ('assigned','in_progress','review','blocked')",
                params![next_task_status, now_ms, row.task_id],
            )?;
            tx.execute(
                "UPDATE swarm_members SET status=CASE WHEN ?1='idle' THEN 'idle' ELSE status END, \
                 updated_at_ms=?2 WHERE id=?3 AND status='busy'",
                params![if next_task_status == "pending" { "idle" } else { "keep" }, now_ms, row.member_id],
            )?;
            events.push(NewEvent::new(
                "lease.invalidated_on_restart",
                json!({
                    "swarmId": row.swarm_id,
                    "taskId": row.task_id,
                    "leaseId": row.lease_id,
                    "memberId": row.member_id,
                    "fencingToken": row.fencing_token,
                    "previousEpoch": old_epoch,
                    "runtimeEpoch": new_epoch,
                    "taskStatus": next_task_status,
                    "reason": "runtime epoch changed across restart/upgrade",
                }),
            ));
        }
        if !events.is_empty() {
            events.push(NewEvent::new(
                "runtime.epoch_changed",
                json!({
                    "previousEpoch": old_epoch,
                    "runtimeEpoch": new_epoch,
                    "invalidatedLeases": rows.len(),
                }),
            ));
        }
        for swarm_id in affected_swarms {
            let swarm_state: String = tx
                .query_row(
                    "SELECT state FROM swarms WHERE id=?1",
                    params![swarm_id],
                    |r| r.get(0),
                )
                .unwrap_or_else(|_| "paused".to_string());
            if matches!(swarm_state.as_str(), "running" | "created") {
                let _ = schedule_swarm(tx, &swarm_id, now_ms, &mut events);
            }
        }
        Ok((rows.len(), events))
    })
}

struct ActiveLease {
    lease_id: String,
    task_id: String,
    swarm_id: String,
    member_id: String,
    attempt: i64,
    fencing_token: i64,
    expires_at_ms: i64,
    task_status: String,
    assignee: Option<String>,
    runtime_epoch: i64,
}

fn validate_lease(
    tx: &Transaction<'_>,
    lease_id: &str,
    fencing_token: i64,
    now_ms: i64,
) -> Result<ActiveLease, RpcError> {
    let lease = validate_control_lease(tx, lease_id, fencing_token, now_ms)?;
    if lease.task_status == "paused" {
        return Err(conflict("task paused; only lease renewal checks and pause acknowledgement allowed"));
    }
    Ok(lease)
}

fn validate_control_lease(
    tx: &Transaction<'_>,
    lease_id: &str,
    fencing_token: i64,
    now_ms: i64,
) -> Result<ActiveLease, RpcError> {
    let row = load_lease(tx, lease_id)?;
    check_control_lease(tx, row, fencing_token, now_ms)
}

fn load_lease(tx: &Transaction<'_>, lease_id: &str) -> Result<ActiveLease, RpcError> {
    tx.query_row(
            "SELECT l.lease_id,l.task_id,l.swarm_id,l.member_id,l.attempt,l.fencing_token,l.expires_at_ms,\
             t.status,t.assignee_member_id,l.runtime_epoch \
             FROM task_leases l JOIN tasks t ON t.id=l.task_id WHERE l.lease_id=?1",
            params![lease_id],
            |r| {
                Ok(ActiveLease {
                    lease_id: r.get(0)?,
                    task_id: r.get(1)?,
                    swarm_id: r.get(2)?,
                    member_id: r.get(3)?,
                    attempt: r.get(4)?,
                    fencing_token: r.get(5)?,
                    expires_at_ms: r.get(6)?,
                    task_status: r.get(7)?,
                    assignee: r.get(8)?,
                    runtime_epoch: r.get(9)?,
                })
            },
        )
        .optional()
        .map_err(internal)?
        .ok_or_else(|| not_found("lease not found"))
}

fn check_control_lease(tx: &Transaction<'_>, row: ActiveLease, fencing_token: i64, now_ms: i64) -> Result<ActiveLease, RpcError> {
    let lease_id = &row.lease_id;
    let status: String = tx
        .query_row(
            "SELECT status FROM task_leases WHERE lease_id=?1",
            params![lease_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if status != "active" {
        return Err(conflict("lease is no longer active"));
    }
    if row.fencing_token != fencing_token {
        return Err(conflict("stale lease fencing token"));
    }
    if row.runtime_epoch != runtime_lease_epoch(tx) {
        return Err(conflict(
            "stale runtime epoch lease; re-acquire a new lease",
        ));
    }
    if now_ms > row.expires_at_ms {
        tx.execute(
            "UPDATE task_leases SET status='expired', ended_at_ms=?1 WHERE lease_id=?2",
            params![now_ms, lease_id],
        )
        .map_err(tx_err)?;
        return Err(conflict("lease expired"));
    }
    let swarm: String = tx
        .query_row(
            "SELECT state FROM swarms WHERE id=?1",
            params![row.swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if matches!(swarm.as_str(), "paused" | "cancelled") {
        return Err(conflict(format!("swarm is {swarm}")));
    }
    if row.assignee.as_deref() != Some(row.member_id.as_str()) {
        return Err(conflict("lease owner no longer owns the task"));
    }
    let _ = row.task_status;
    Ok(row)
}

struct WriterRow {
    writer_id: String,
    swarm_id: String,
    member_id: String,
    task_id: String,
    kind: String,
    lease_id: Option<String>,
    fencing_token: Option<i64>,
    ended_at_ms: Option<i64>,
}

fn load_writer(tx: &Transaction<'_>, writer_id: &str) -> Result<Option<WriterRow>, RpcError> {
    tx.query_row(
        "SELECT writer_id,swarm_id,member_id,task_id,kind,lease_id,fencing_token,ended_at_ms \
         FROM task_writers WHERE writer_id=?1",
        params![writer_id],
        |r| {
            Ok(WriterRow {
                writer_id: r.get(0)?,
                swarm_id: r.get(1)?,
                member_id: r.get(2)?,
                task_id: r.get(3)?,
                kind: r.get(4)?,
                lease_id: r.get(5)?,
                fencing_token: r.get(6)?,
                ended_at_ms: r.get(7)?,
            })
        },
    )
    .optional()
    .map_err(internal)
}

fn active_writer_on_task(tx: &Transaction<'_>, task_id: &str) -> Result<bool, RpcError> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_writers WHERE task_id=?1 AND ended_at_ms IS NULL)",
        params![task_id],
        |r| r.get(0),
    )
    .map_err(internal)
}

fn active_writers(tx: &Transaction<'_>, swarm_id: &str) -> Result<bool, RpcError> {
    tx.query_row(
        "WITH RECURSIVE tree(id) AS (SELECT ?1 UNION ALL SELECT s.id FROM swarms s \
         JOIN tree ON s.parent_swarm_id=tree.id) \
         SELECT EXISTS(SELECT 1 FROM task_writers w JOIN tree ON tree.id=w.swarm_id \
         WHERE w.ended_at_ms IS NULL)",
        params![swarm_id],
        |r| r.get(0),
    )
    .map_err(internal)
}

fn writer_assignment_active(
    tx: &Transaction<'_>,
    writer: &WriterRow,
    now_ms: i64,
) -> Result<bool, RpcError> {
    let state: Option<String> = tx
        .query_row(
            "SELECT state FROM swarms WHERE id=?1",
            params![writer.swarm_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    if state.as_deref() != Some("running") {
        return Ok(false);
    }
    match writer.kind.as_str() {
        "task" => {
            let Some(lease_id) = writer.lease_id.as_deref() else {
                return Ok(false);
            };
            let Some(token) = writer.fencing_token else {
                return Ok(false);
            };
            let row: Option<(
                String,
                i64,
                String,
                String,
                String,
                i64,
                String,
                Option<String>,
                String,
            )> = tx
                .query_row(
                    "SELECT l.status,l.fencing_token,l.task_id,l.swarm_id,l.member_id,l.expires_at_ms,\
                     t.status,t.assignee_member_id,t.swarm_id \
                     FROM task_leases l JOIN tasks t ON t.id=l.task_id WHERE l.lease_id=?1",
                    params![lease_id],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                        ))
                    },
                )
                .optional()
                .map_err(internal)?;
            let Some((
                lease_status,
                lease_token,
                lease_task,
                lease_swarm,
                lease_member,
                expires_at_ms,
                task_status,
                assignee,
                task_swarm,
            )) = row
            else {
                return Ok(false);
            };
            if lease_status != "active"
                || lease_token != token
                || now_ms > expires_at_ms
                || lease_task != writer.task_id
                || lease_swarm != writer.swarm_id
                || lease_member != writer.member_id
                || task_swarm != writer.swarm_id
                || assignee.as_deref() != Some(writer.member_id.as_str())
                || !matches!(task_status.as_str(), "assigned" | "in_progress" | "blocked")
            {
                return Ok(false);
            }
            Ok(true)
        }
        "review" => {
            let row: Option<(String, Option<String>, String)> = tx
                .query_row(
                    "SELECT status,assignee_member_id,swarm_id FROM tasks WHERE id=?1",
                    params![writer.task_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(internal)?;
            let Some((status, assignee, swarm_id)) = row else {
                return Ok(false);
            };
            if swarm_id != writer.swarm_id
                || status != "review"
                || assignee.as_deref() == Some(writer.member_id.as_str())
            {
                return Ok(false);
            }
            let member_exists: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM swarm_members WHERE id=?1 AND swarm_id=?2",
                    params![writer.member_id, writer.swarm_id],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            Ok(member_exists > 0)
        }
        _ => Ok(false),
    }
}

fn writer_begin(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let member_id = req_str(object, "memberId")?;
    let task_id = req_str(object, "taskId")?;
    let review = match object.get("review") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(invalid("review must be a boolean")),
    };
    let (state, ..) = swarm_state(tx, swarm_id)?;
    if state != "running" {
        return Err(conflict(format!("swarm is {state}, not running")));
    }
    let member_exists: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM swarm_members WHERE id=?1 AND swarm_id=?2",
            params![member_id, swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if member_exists == 0 {
        return Err(not_found("member not found in swarm"));
    }
    let task_row: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT status,assignee_member_id FROM tasks WHERE id=?1 AND swarm_id=?2",
            params![task_id, swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((task_status, assignee)) = task_row else {
        return Err(not_found("task not found in swarm"));
    };
    if active_writer_on_task(tx, task_id)? {
        return Err(conflict("task already has an active writer"));
    }
    let (kind, lease_id, fencing_token) = if review {
        if object
            .get("leaseId")
            .map(|value| !value.is_null())
            .unwrap_or(false)
            || object
                .get("fencingToken")
                .map(|value| !value.is_null())
                .unwrap_or(false)
        {
            return Err(invalid(
                "review writers must not supply leaseId or fencingToken",
            ));
        }
        if task_status != "review" {
            return Err(conflict("task is not awaiting review"));
        }
        if assignee.as_deref() == Some(member_id) {
            return Err(conflict(
                "implementer cannot independently review their own work",
            ));
        }
        ("review".to_string(), None, None)
    } else {
        let lease_id = req_str(object, "leaseId")?;
        let token = object
            .get("fencingToken")
            .and_then(Value::as_i64)
            .ok_or_else(|| invalid("fencingToken must be an integer"))?;
        let lease = validate_lease(tx, lease_id, token, now_ms)?;
        if lease.swarm_id != swarm_id || lease.task_id != task_id || lease.member_id != member_id {
            return Err(conflict("lease does not match writer assignment"));
        }
        if !matches!(task_status.as_str(), "assigned" | "in_progress" | "blocked") {
            return Err(conflict(format!(
                "task in status {task_status} cannot accept a writer"
            )));
        }
        if assignee.as_deref() != Some(member_id) {
            return Err(conflict("member is not the task assignee"));
        }
        (
            "task".to_string(),
            Some(lease.lease_id),
            Some(lease.fencing_token),
        )
    };
    let writer_id = format!("w-{}", uuid_v4());
    tx.execute(
        "INSERT INTO task_writers(writer_id,swarm_id,member_id,task_id,kind,lease_id,fencing_token,created_at_ms) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            writer_id,
            swarm_id,
            member_id,
            task_id,
            kind,
            lease_id,
            fencing_token,
            now_ms
        ],
    )
    .map_err(tx_err)?;
    let mut payload = json!({
        "writerId": writer_id,
        "swarmId": swarm_id,
        "memberId": member_id,
        "taskId": task_id,
        "kind": kind,
    });
    if let Some(lease_id) = &lease_id {
        payload["leaseId"] = json!(lease_id);
    }
    if let Some(fencing_token) = fencing_token {
        payload["fencingToken"] = json!(fencing_token);
    }
    let events = vec![NewEvent::new("worker.writer_registered", payload)];
    Ok((json!({ "writerId": writer_id }), events))
}

fn writer_check(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let writer_id = req_str(object, "writerId")?;
    let Some(writer) = load_writer(tx, writer_id)? else {
        return Err(not_found("writer not found"));
    };
    let active = if writer.ended_at_ms.is_some() {
        false
    } else {
        writer_assignment_active(tx, &writer, now_ms)?
    };
    let swarm_state_name: String = tx
        .query_row(
            "SELECT state FROM swarms WHERE id=?1",
            params![writer.swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let task_paused: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE id=?1 AND \
             (pause_requested_at_ms IS NOT NULL OR status='paused')",
            params![writer.task_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    Ok((
        json!({
            "active": active,
            "swarmState": swarm_state_name,
            "pauseRequested": task_paused > 0,
            "taskPauseRequested": task_paused > 0,
        }),
        Vec::new(),
    ))
}

fn writer_end(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let writer_id = req_str(object, "writerId")?;
    let Some(writer) = load_writer(tx, writer_id)? else {
        return Err(not_found("writer not found"));
    };
    if writer.ended_at_ms.is_some() {
        return Ok((
            json!({ "writerId": writer.writer_id, "ended": true }),
            Vec::new(),
        ));
    }
    tx.execute(
        "UPDATE task_writers SET ended_at_ms=?1 WHERE writer_id=?2 AND ended_at_ms IS NULL",
        params![now_ms, writer_id],
    )
    .map_err(tx_err)?;
    let swarm_state_name: Option<String> = tx
        .query_row(
            "SELECT state FROM swarms WHERE id=?1",
            params![writer.swarm_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let mut events = Vec::new();
    let mut acknowledged = false;
    if writer.kind == "task" {
        if let (Some(lease_id), Some(token)) = (writer.lease_id.as_deref(), writer.fencing_token) {
            let lease_row: Option<(String, String, String, String, i64, i64, String)> = tx
                .query_row(
                    "SELECT l.status,l.task_id,l.member_id,l.swarm_id,l.attempt,l.fencing_token,t.status \
                     FROM task_leases l JOIN tasks t ON t.id=l.task_id WHERE l.lease_id=?1",
                    params![lease_id],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                        ))
                    },
                )
                .optional()
                .map_err(internal)?;
            if let Some((
                lease_status,
                lease_task,
                lease_member,
                lease_swarm,
                attempt,
                lease_token,
                task_status,
            )) = lease_row
            {
                if lease_status == "active"
                    && lease_task == writer.task_id
                    && lease_member == writer.member_id
                    && lease_swarm == writer.swarm_id
                    && lease_token == token
                    && matches!(task_status.as_str(), "assigned" | "in_progress" | "blocked")
                    && swarm_state_name.as_deref() == Some("pause_requested")
                {
                    end_lease(tx, lease_id, "released", now_ms)?;
                    tx.execute(
                        "UPDATE tasks SET status='paused', lease_id=NULL, assignee_member_id=NULL, \
                         updated_at_ms=?1 WHERE id=?2",
                        params![now_ms, writer.task_id],
                    )
                    .map_err(tx_err)?;
                    tx.execute(
                        "UPDATE swarm_members SET status='paused', updated_at_ms=?1 \
                         WHERE id=?2 AND swarm_id=?3 AND status='busy'",
                        params![now_ms, writer.member_id, writer.swarm_id],
                    )
                    .map_err(tx_err)?;
                    events.push(NewEvent::new(
                        "lease.pause_acknowledged",
                        json!({
                            "swarmId": writer.swarm_id,
                            "taskId": writer.task_id,
                            "memberId": writer.member_id,
                            "leaseId": lease_id,
                            "attempt": attempt,
                            "note": "writer stopped after cooperative pause request",
                            "acknowledgedAtMs": now_ms,
                            "writerId": writer_id,
                        }),
                    ));
                    events.push(NewEvent::new(
                        "task.paused",
                        json!({
                            "swarmId": writer.swarm_id,
                            "taskId": writer.task_id,
                            "memberId": writer.member_id,
                            "reason": "writer_stopped_pause_ack",
                            "workspaceRetained": true,
                        }),
                    ));
                    acknowledged = true;
                }
            }
        }
    }
    events.push(NewEvent::new(
        "worker.writer_ended",
        json!({
            "writerId": writer_id,
            "swarmId": writer.swarm_id,
            "memberId": writer.member_id,
            "taskId": writer.task_id,
            "kind": writer.kind,
            "pauseAcknowledged": acknowledged,
            "endedAtMs": now_ms,
        }),
    ));
    sweep_pending_pauses(tx, now_ms, &mut events)?;
    if swarm_state_name.as_deref() == Some("running") {
        schedule_swarm(tx, &writer.swarm_id, now_ms, &mut events)?;
    }
    Ok((
        json!({ "writerId": writer.writer_id, "ended": true }),
        events,
    ))
}

fn renew_lease(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let lease_id = req_str(object, "leaseId")?;
    let fencing_token = object
        .get("fencingToken")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("fencingToken must be an integer"))?;
    let lease = validate_control_lease(tx, lease_id, fencing_token, now_ms)?;
    let swarm_state_name: String = tx
        .query_row(
            "SELECT state FROM swarms WHERE id=?1",
            params![lease.swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let (budget, spent): (f64, f64) = tx
        .query_row(
            "SELECT budget_cny,spent_cny FROM swarms WHERE id=?1",
            params![lease.swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(internal)?;
    if budget > 0.0 && spent >= budget - 1e-9 {
        return Err(conflict(
            "swarm budget exhausted; lease will not be renewed",
        ));
    }
    let required_json: Option<String> = tx
        .query_row(
            "SELECT required_capabilities_json FROM tasks WHERE id=?1",
            params![lease.task_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .flatten();
    let member_caps_json: Option<String> = tx
        .query_row(
            "SELECT capabilities_json FROM swarm_members WHERE id=?1 AND status!='stopped'",
            params![lease.member_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    if let (Some(required_json), Some(member_caps_json)) =
        (required_json.as_deref(), member_caps_json.as_deref())
    {
        let required: Vec<String> = serde_json::from_str(required_json).unwrap_or_default();
        let granted: Vec<String> = serde_json::from_str(member_caps_json).unwrap_or_default();
        if required.iter().any(|cap| !granted.contains(cap)) {
            return Err(conflict(
                "member no longer holds required task capabilities; lease not renewed",
            ));
        }
    } else if member_caps_json.is_none() {
        return Err(conflict("lease member is stopped or missing"));
    }
    let task_pause_requested: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE id=?1 AND pause_requested_at_ms IS NOT NULL",
            params![lease.task_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if swarm_state_name == "pause_requested" || task_pause_requested > 0 {
        // A pause request stops extending write authority; the lease remains usable only
        // until its existing expiry or the cooperative deadline for saving a safe point.
        return Ok((
            json!({
                "leaseId": lease.lease_id,
                "expiresAtMs": lease.expires_at_ms,
                "pauseRequested": true,
                "swarmState": swarm_state_name,
                "taskId": lease.task_id,
            }),
            Vec::new(),
        ));
    }
    let ttl = opt_i64(object, "ttlMs", DEFAULT_LEASE_TTL_MS)?;
    if ttl <= 0 || ttl > 3_600_000 {
        return Err(invalid("ttlMs must be between 1 and 3600000"));
    }
    let expires_at_ms = now_ms + ttl;
    tx.execute(
        "UPDATE task_leases SET expires_at_ms=?1 WHERE lease_id=?2",
        params![expires_at_ms, lease.lease_id],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarm_members SET last_heartbeat_ms=?1, updated_at_ms=?1 WHERE id=?2",
        params![now_ms, lease.member_id],
    )
    .map_err(tx_err)?;
    let events = vec![NewEvent::new(
        "lease.renewed",
        json!({
            "swarmId": lease.swarm_id,
            "taskId": lease.task_id,
            "leaseId": lease.lease_id,
            "memberId": lease.member_id,
            "fencingToken": lease.fencing_token,
            "expiresAtMs": expires_at_ms,
        }),
    )];
    Ok((
        json!({ "leaseId": lease.lease_id, "expiresAtMs": expires_at_ms }),
        events,
    ))
}

fn heartbeat(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let member_id = req_str(object, "memberId")?;
    let updated = tx
        .execute(
            "UPDATE swarm_members SET last_heartbeat_ms=?1, updated_at_ms=?1 WHERE id=?2",
            params![now_ms, member_id],
        )
        .map_err(tx_err)?;
    if updated == 0 {
        return Err(not_found("member not found"));
    }
    let ready: Option<String> = tx.query_row(
        "SELECT swarm_id FROM swarm_members m WHERE m.id=?1 AND m.status='idle' \
         AND EXISTS(SELECT 1 FROM tasks t WHERE t.swarm_id=m.swarm_id AND t.status='ready')",
        params![member_id], |r| r.get(0),
    ).optional().map_err(internal)?;
    let mut events = Vec::new();
    if let Some(id) = ready {
        if software_project(tx, &id)? {
            schedule_swarm(tx, &id, now_ms, &mut events)?;
        }
    }
    Ok((json!({ "memberId": member_id, "atMs": now_ms }), events))
}

fn add_deliverable(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let task_id = req_str(object, "taskId")?;
    let swarm_id: String = tx
        .query_row(
            "SELECT swarm_id FROM tasks WHERE id=?1",
            params![task_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .ok_or_else(|| not_found("task not found"))?;
    let kind = req_str(object, "kind")?;
    let summary = opt_str(object, "summary").unwrap_or("");
    let digest = opt_str(object, "digest");
    if let Some(digest) = digest {
        if !crate::objects::is_valid_digest(digest) {
            return Err(invalid("digest must be 64 lowercase hex characters"));
        }
    }
    let ref_uri = opt_str(object, "refUri");
    if digest.is_none() && ref_uri.is_none() && summary.is_empty() {
        return Err(invalid("deliverable requires digest, refUri or summary"));
    }
    let idempotency_key = opt_str(object, "idempotencyKey");
    let evidence = object.get("evidence").cloned().unwrap_or_else(|| json!({}));
    let evidence_json = evidence.to_string();
    let mut member_id = opt_str(object, "memberId").map(str::to_string);
    let lease_ref = match (
        opt_str(object, "leaseId"),
        object.get("fencingToken").and_then(Value::as_i64),
    ) {
        (Some(lease_id), Some(token)) => Some((lease_id, token)),
        _ => None,
    };
    // Resolve the requesting member without requiring the lease to still be active,
    // so an exact retry of an already stored deliverable is idempotent.
    let retry_member = if let Some((lease_id, token)) = lease_ref {
        tx.query_row(
            "SELECT member_id FROM task_leases WHERE lease_id=?1 AND task_id=?2 AND fencing_token=?3",
            params![lease_id, task_id, token],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(internal)?
        .or(member_id.clone())
    } else {
        member_id.clone()
    };
    if let Some(key) = idempotency_key {
        let existing: Option<(String, Option<String>, String, Option<String>, Option<String>, String, String)> = tx
            .query_row(
                "SELECT id,member_id,kind,digest,ref_uri,summary,evidence_json FROM deliverables \
                 WHERE task_id=?1 AND idempotency_key=?2",
                params![task_id, key],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()
            .map_err(internal)?;
        if let Some((existing_id, existing_member, existing_kind, existing_digest, existing_ref, existing_summary, existing_evidence)) = existing {
            if existing_kind != kind
                || existing_digest.as_deref() != digest
                || existing_ref.as_deref() != ref_uri
                || existing_summary != summary
                || existing_member != retry_member
                || existing_evidence != evidence_json
            {
                return Err(conflict("idempotency key belongs to another deliverable"));
            }
            return Ok((json!({ "deliverableId": existing_id, "duplicate": true }), Vec::new()));
        }
    }
    // Content deduplication catches retries that omitted an explicit idempotency key.
    let duplicate: Option<String> = tx
        .query_row(
            "SELECT id FROM deliverables WHERE task_id=?1 AND member_id IS ?2 AND kind=?3 \
             AND digest IS ?4 AND ref_uri IS ?5 AND summary=?6 AND evidence_json=?7 \
             ORDER BY created_at_ms LIMIT 1",
            params![task_id, retry_member, kind, digest, ref_uri, summary, evidence_json],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    if let Some(existing_id) = duplicate {
        return Ok((json!({ "deliverableId": existing_id, "duplicate": true }), Vec::new()));
    }
    if let Some((lease_id, token)) = lease_ref {
        let lease = validate_lease(tx, lease_id, token, now_ms)?;
        if lease.task_id != task_id {
            return Err(conflict("lease belongs to a different task"));
        }
        member_id = Some(lease.member_id);
    }
    let id = format!("d-{}", uuid_v4());
    tx.execute(
        "INSERT INTO deliverables(id,swarm_id,task_id,member_id,kind,digest,ref_uri,summary,evidence_json,created_at_ms,idempotency_key) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![
            id,
            swarm_id,
            task_id,
            member_id,
            kind,
            digest,
            ref_uri,
            summary,
            evidence_json,
            now_ms,
            idempotency_key
        ],
    )
    .map_err(tx_err)?;
    if let Some(digest) = digest {
        if crate::objects::is_valid_digest(digest) {
            tx.execute(
                "INSERT OR REPLACE INTO object_refs(owner_kind,owner_id,role,digest,created_at_ms) \
                 SELECT 'deliverable',?1,'content',?2,?3 \
                 WHERE EXISTS(SELECT 1 FROM objects WHERE digest=?2)",
                params![id, digest, now_ms],
            )
            .map_err(tx_err)?;
        }
    }
    let mut events = vec![NewEvent::new(
        "deliverable.added",
        json!({
            "deliverableId": id,
            "swarmId": swarm_id,
            "taskId": task_id,
            "memberId": member_id,
            "kind": kind,
            "digest": digest,
            "refUri": ref_uri,
        }),
    )];
    invalidate_task_acceptance(
        tx,
        &swarm_id,
        task_id,
        "new_deliverable",
        now_ms,
        &mut events,
    )?;
    Ok((json!({ "deliverableId": id }), events))
}

fn task_progress(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let lease_id = req_str(object, "leaseId")?;
    let token = object
        .get("fencingToken")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("fencingToken must be an integer"))?;
    let stage = match opt_str(object, "stage").unwrap_or("progress") {
        "started" => "started",
        "progress" => "progress",
        "blocked" => "blocked",
        other => return Err(invalid(format!("unknown progress stage {other:?}"))),
    };
    let lease = validate_lease(tx, lease_id, token, now_ms)?;
    // Stage progress proves activity; heartbeat/renew alone never resets the stall clock.
    tx.execute(
        "UPDATE task_leases SET last_progress_at_ms=?1, stalled_notified_at_ms=NULL, \
         stalled_escalated_at_ms=NULL WHERE lease_id=?2",
        params![now_ms, lease.lease_id],
    )
    .map_err(tx_err)?;
    let status = match stage {
        "started" => "in_progress",
        "blocked" => "blocked",
        _ => "in_progress",
    };
    if stage == "started" || stage == "progress" {
        tx.execute(
            "UPDATE tasks SET status=?1, updated_at_ms=?2 WHERE id=?3",
            params![status, now_ms, lease.task_id],
        )
        .map_err(tx_err)?;
    } else {
        tx.execute(
            "UPDATE tasks SET status='blocked', updated_at_ms=?1 WHERE id=?2",
            params![now_ms, lease.task_id],
        )
        .map_err(tx_err)?;
    }
    let event_kind = if stage == "blocked" {
        "task.blocked"
    } else {
        "task.progress"
    };
    let message = opt_str(object, "message").unwrap_or("");
    let events = vec![NewEvent::new(
        event_kind,
        json!({
            "swarmId": lease.swarm_id,
            "taskId": lease.task_id,
            "memberId": lease.member_id,
            "leaseId": lease.lease_id,
            "attempt": lease.attempt,
            "stage": stage,
            "message": message,
        }),
    )];
    Ok((
        json!({ "taskId": lease.task_id, "status": status, "stage": stage }),
        events,
    ))
}

fn end_lease(
    tx: &Transaction<'_>,
    lease_id: &str,
    status: &str,
    now_ms: i64,
) -> Result<(), RpcError> {
    tx.execute(
        "UPDATE task_leases SET status=?1, ended_at_ms=?2 WHERE lease_id=?3",
        params![status, now_ms, lease_id],
    )
    .map_err(tx_err)?;
    Ok(())
}

/// Minimum mandatory quality layers for a task risk level (017).
pub fn required_quality_layers(risk: &str) -> Vec<&'static str> {
    match risk {
        "low" => vec!["L1"],
        "medium" => vec!["L1", "L2"],
        _ => vec!["L1", "L2", "L3", "L4"],
    }
}

fn complete_task(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let lease_id = req_str(object, "leaseId")?;
    let token = object
        .get("fencingToken")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("fencingToken must be an integer"))?;
    if let Some((lease_status, lease_task, attempt, lease_token)) = tx
        .query_row(
            "SELECT status,task_id,attempt,fencing_token FROM task_leases WHERE lease_id=?1",
            params![lease_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()
        .map_err(internal)?
    {
        if lease_status == "released" && lease_token == token {
            let attempt_result: Option<String> = tx
                .query_row(
                    "SELECT result FROM task_attempts WHERE task_id=?1 AND attempt=?2",
                    params![lease_task, attempt],
                    |r| r.get(0),
                )
                .optional()
                .map_err(internal)?;
            if attempt_result.as_deref() == Some("completed") {
                let task_status: String = tx
                    .query_row(
                        "SELECT status FROM tasks WHERE id=?1",
                        params![lease_task],
                        |r| r.get(0),
                    )
                    .map_err(internal)?;
                return Ok((
                    json!({ "taskId": lease_task, "status": task_status, "duplicate": true }),
                    Vec::new(),
                ));
            }
        }
    }
    let lease = validate_lease(tx, lease_id, token, now_ms)?;
    finish_attempt(tx, &lease, now_ms, false)
}

// Human submissions use the interrupted attempt for attribution and reviewer
// exclusion, never reactivating its lease or freeing a now-busy member.
fn finish_attempt(tx: &Transaction<'_>, lease: &ActiveLease, now_ms: i64, human: bool) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let (risk, task_acceptance): (String, String) = tx
        .query_row(
            "SELECT risk,acceptance_json FROM tasks WHERE id=?1",
            params![lease.task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(internal)?;
    let deliverables: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM deliverables WHERE task_id=?1",
            params![lease.task_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if deliverables == 0 {
        return Err(conflict("cannot complete task without a deliverable"));
    }
    // L1 applicable verification evidence: objective digest/refUri or non-empty
    // structured evidence (compile/test/self-check results) — a bare prose summary
    // is not enough to pass a task gate.
    let l1_evidence: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM deliverables WHERE task_id=?1 AND ( \
               (digest IS NOT NULL AND digest != '') OR \
               (ref_uri IS NOT NULL AND ref_uri != '') OR \
               (TRIM(COALESCE(summary,'')) != '' AND kind IN ('test','command','commit','report') AND \
                evidence_json NOT IN ('{}','', 'null')) OR \
               (evidence_json NOT IN ('{}', '', 'null') AND json_valid(evidence_json) AND \
                json_type(evidence_json) = 'object' AND evidence_json != '{}') \
             )",
            params![lease.task_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if l1_evidence == 0 {
        return Err(conflict(
            "L1 verification evidence required: deliverable needs a digest, refUri, or non-empty evidence",
        ));
    }
    let task_criteria: Vec<Value> = serde_json::from_str(&task_acceptance).unwrap_or_default();
    if !task_criteria.is_empty() {
        let failed: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM acceptance_states WHERE swarm_id=?1 AND status='failed'",
                params![lease.swarm_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if failed > 0 {
            return Err(conflict("required acceptance criteria failed"));
        }
    }
    if human {
        tx.execute("UPDATE tasks SET assignee_member_id=?2, pause_requested_at_ms=NULL, reviewed_by=NULL WHERE id=?1",
            params![lease.task_id, lease.member_id]).map_err(tx_err)?;
        tx.execute("DELETE FROM task_interrupts WHERE task_id=?1", [&lease.task_id]).map_err(tx_err)?;
    } else {
        end_lease(tx, &lease.lease_id, "released", now_ms)?;
        tx.execute("UPDATE swarm_members SET status='idle', updated_at_ms=?1 WHERE id=?2",
            params![now_ms, lease.member_id]).map_err(tx_err)?;
    }
    tx.execute(
        "UPDATE task_attempts SET ended_at_ms=?1, result='completed' \
         WHERE task_id=?2 AND attempt=?3",
        params![now_ms, lease.task_id, lease.attempt],
    )
    .map_err(tx_err)?;
    let mut events = Vec::new();
    let branch_for_queue: Option<String> = tx
        .query_row(
            "SELECT branch FROM tasks WHERE id=?1",
            params![lease.task_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .flatten();
    let human_work = human || tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM human_handoffs WHERE task_id=?1 AND outcome IS NOT NULL
         AND json_extract(package_json,'$.attempt')=?2)", params![lease.task_id,lease.attempt], |r|r.get::<_,bool>(0),
    ).map_err(internal)?;
    clear_infra_state(tx, &lease.task_id)?;
    let final_status = if risk == "low" && !human_work {
        tx.execute(
            "UPDATE tasks SET status='completed', lease_id=NULL, updated_at_ms=?1 WHERE id=?2",
            params![now_ms, lease.task_id],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "task.quality_gates",
            json!({
                "swarmId": lease.swarm_id,
                "taskId": lease.task_id,
                "risk": risk,
                "requiredLayers": required_quality_layers(&risk),
                "l1Evidence": l1_evidence > 0,
                "reviewRequired": false,
            }),
        ));
        events.push(NewEvent::new(
            "task.completed",
            json!({
                "swarmId": lease.swarm_id,
                "taskId": lease.task_id,
                "memberId": lease.member_id,
                "attempt": lease.attempt,
                "deliverables": deliverables,
            }),
        ));
        "completed"
    } else {
        tx.execute(
            "UPDATE tasks SET status='review', lease_id=NULL, review_passed=0, updated_at_ms=?1 WHERE id=?2",
            params![now_ms, lease.task_id],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "task.quality_gates",
            json!({
                "swarmId": lease.swarm_id,
                "taskId": lease.task_id,
                "risk": risk,
                "requiredLayers": required_quality_layers(&risk),
                "l1Evidence": l1_evidence > 0,
                "reviewRequired": true,
            }),
        ));
        events.push(NewEvent::new(
            "task.review_required",
            json!({
                "swarmId": lease.swarm_id,
                "taskId": lease.task_id,
                "risk": risk,
                "memberId": lease.member_id,
                "deliverables": deliverables,
            }),
        ));
        "review"
    };
    if final_status == "completed" {
        if let Some(branch) = branch_for_queue {
            let queue_id: i64 = tx
                .query_row(
                    "INSERT INTO integration_queue(swarm_id,task_id,branch,status,created_at_ms,updated_at_ms) \
                     VALUES(?1,?2,?3,'queued',?4,?4) RETURNING id",
                    params![lease.swarm_id, lease.task_id, branch, now_ms],
                    |r| r.get(0),
                )
                .map_err(tx_err)?;
            events.push(NewEvent::new(
                "integration.queued",
                json!({
                    "swarmId": lease.swarm_id,
                    "taskId": lease.task_id,
                    "queueId": queue_id,
                    "branch": branch,
                }),
            ));
        }
        schedule_swarm(tx, &lease.swarm_id, now_ms, &mut events)?;
        check_swarm_completion(tx, &lease.swarm_id, now_ms, &mut events)?;
    }
    Ok((
        json!({ "taskId": lease.task_id, "status": final_status }),
        events,
    ))
}

const INFRA_KEY_PREFIX: &str = "infra_block:";
const MAX_INFRA_FAILURES: i64 = 5;

fn infra_retry_delay_ms(failures: i64) -> Option<i64> {
    match failures {
        1 => Some(5_000),
        2 => Some(15_000),
        3 => Some(45_000),
        4 => Some(120_000),
        5 => Some(300_000),
        _ => None,
    }
}

fn clear_infra_state(tx: &Transaction<'_>, task_id: &str) -> Result<(), RpcError> {
    tx.execute(
        "DELETE FROM runtime_meta WHERE key=?1",
        params![format!("{INFRA_KEY_PREFIX}{task_id}")],
    )
    .map_err(tx_err)?;
    Ok(())
}

fn store_infra_state(tx: &Transaction<'_>, task_id: &str, state: &Value) -> Result<(), RpcError> {
    tx.execute(
        "INSERT INTO runtime_meta(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![format!("{INFRA_KEY_PREFIX}{task_id}"), state.to_string()],
    )
    .map_err(tx_err)?;
    Ok(())
}

fn upstream_pause_detail(swarm_id: &str, task_id: &str, failures: i64, now_ms: i64) -> Value {
    json!({
        "swarmId": swarm_id,
        "reason": "upstream_unavailable",
        "source": "scheduler",
        "requestedBy": "runtime",
        "atMs": now_ms,
        "taskId": task_id,
        "infrastructureFailures": failures,
        "blockedReason": format!("模型上游持续不可用，已完成 {failures} 次基础设施重试；任务尝试次数未消耗"),
        "actionRequired": "swarm.resume",
        "hint": "确认模型路由已恢复后执行 swarm resume；管理员可通过切换可使用路由并重启 Runtime 处理。",
    })
}

/// Sustained provider outage returns the lease without charging a normal task attempt.
/// A bounded number of automatic cooldown rounds preserves progress; after that the
/// task stays blocked and (once no other writer is active) the project pauses explicitly.
fn infrastructure_failure(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let lease_id = req_str(object, "leaseId")?;
    let token = object.get("fencingToken").and_then(Value::as_i64)
        .ok_or_else(|| invalid("fencingToken must be an integer"))?;
    let reason_code = opt_str(object, "reasonCode").unwrap_or("model_upstream_unavailable");
    if !matches!(reason_code, "model_upstream_unavailable" | "upstream_unavailable") {
        return Err(invalid("unsupported infrastructure failure reason"));
    }
    let lease = validate_lease(tx, lease_id, token, now_ms)?;
    let attempt: i64 = tx.query_row(
        "SELECT attempt FROM tasks WHERE id=?1", params![lease.task_id], |r| r.get(0),
    ).map_err(internal)?;
    end_lease(tx, &lease.lease_id, "released", now_ms)?;
    // This dispatch never became a real task attempt. Keep the audit in events and
    // infrastructure state, remove its provisional assignment row, and restore the budget.
    let provisional = tx.execute(
        "DELETE FROM task_attempts WHERE task_id=?1 AND attempt=?2 AND ended_at_ms IS NULL",
        params![lease.task_id, attempt],
    ).map_err(tx_err)? as i64;
    // A continuation reuses an existing attempt and has no provisional row: leave
    // that already-counted attempt unchanged either way.
    tx.execute(
        "UPDATE tasks SET status='paused', lease_id=NULL, assignee_member_id=NULL, \
         attempt=CASE WHEN ?3 > 0 AND attempt>0 THEN attempt-1 ELSE attempt END, \
         updated_at_ms=?1 WHERE id=?2",
        params![now_ms, lease.task_id, provisional],
    ).map_err(tx_err)?;
    tx.execute(
        "UPDATE swarm_members SET status='idle', updated_at_ms=?1 WHERE id=?2",
        params![now_ms, lease.member_id],
    ).map_err(tx_err)?;
    let raw: Option<String> = tx.query_row(
        "SELECT value FROM runtime_meta WHERE key=?1",
        params![format!("{INFRA_KEY_PREFIX}{}", lease.task_id)],
        |r| r.get(0),
    ).optional().map_err(internal)?;
    let previous = raw.and_then(|v| serde_json::from_str::<Value>(&v).ok()).unwrap_or(Value::Null);
    let failures = previous["failures"].as_i64().unwrap_or(0) + 1;
    let retry_at = infra_retry_delay_ms(failures).map(|d| now_ms + d);
    let mut state = json!({
        "taskId": lease.task_id,
        "swarmId": lease.swarm_id,
        "memberId": lease.member_id,
        "failures": failures,
        "reasonCode": reason_code,
        "lastLeaseId": lease.lease_id,
        "lastFailureAtMs": now_ms,
        "retryAtMs": retry_at,
        "pauseNotified": false,
    });
    let mut events = vec![NewEvent::new(
        "task.infrastructure_blocked",
        json!({
            "swarmId": lease.swarm_id,
            "taskId": lease.task_id,
            "memberId": lease.member_id,
            "leaseId": lease.lease_id,
            "reason": reason_code,
            "infrastructureFailures": failures,
            "maxInfrastructureFailures": MAX_INFRA_FAILURES,
            "preservedAttempt": attempt.saturating_sub(i64::from(provisional > 0)),
            "autoRetry": retry_at.is_some(),
            "nextRetryAtMs": retry_at,
        }),
    )];
    let mut swarm_paused = false;
    if retry_at.is_none() {
        let active_leases: i64 = tx.query_row(
            "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'",
            params![lease.swarm_id], |r| r.get(0),
        ).map_err(internal)?;
        let changed = tx.execute(
            "UPDATE swarms SET state='paused', pause_requested_at_ms=NULL, \
             pause_deadline_at_ms=NULL, updated_at_ms=?1 WHERE id=?2 AND state='running'",
            params![now_ms, lease.swarm_id],
        ).map_err(tx_err)?;
        if active_leases == 0 && changed > 0
            && !active_writers(tx, &lease.swarm_id)? && !supervised_writers(tx, &lease.swarm_id)?
        {
            let detail = upstream_pause_detail(&lease.swarm_id, &lease.task_id, failures, now_ms);
            store_swarm_pause_detail(tx, &lease.swarm_id, &detail)?;
            events.push(NewEvent::new("swarm.paused", detail));
            state["pauseNotified"] = json!(true);
            swarm_paused = true;
        } else if changed > 0 {
            // Leave a concurrent writer alone; restore running until the last one exits.
            tx.execute(
                "UPDATE swarms SET state='running', updated_at_ms=?1 WHERE id=?2 AND state='paused'",
                params![now_ms, lease.swarm_id],
            ).map_err(tx_err)?;
        }
    }
    store_infra_state(tx, &lease.task_id, &state)?;
    Ok((
        json!({
            "taskId": lease.task_id,
            "status": "paused",
            "reason": reason_code,
            "infrastructureFailures": failures,
            "autoRetry": retry_at.is_some(),
            "nextRetryAtMs": retry_at,
            "attemptPreserved": true,
            "swarmPaused": swarm_paused,
        }),
        events,
    ))
}

/// Periodic cooldown recovery for infrastructure-blocked tasks. Does not issue any
/// model request itself; it only returns due tasks to dispatch under the normal
/// capability, worker-heartbeat and lease rules.
pub(crate) fn sweep_infrastructure_blocks(
    tx: &Transaction<'_>,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<(), RpcError> {
    let keys: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT key FROM runtime_meta WHERE key LIKE 'infra_block:%' ORDER BY key",
        ).map_err(internal)?;
        let rows = stmt.query_map([], |r| r.get(0)).map_err(internal)?
            .collect::<Result<Vec<String>, _>>().map_err(internal)?;
        rows
    };
    for key in keys {
        let raw: Option<String> = tx.query_row(
            "SELECT value FROM runtime_meta WHERE key=?1", params![key], |r| r.get(0),
        ).optional().map_err(internal)?;
        let Some(mut state) = raw.and_then(|v| serde_json::from_str::<Value>(&v).ok()) else { continue };
        let Some(task_id) = state["taskId"].as_str().map(str::to_string) else { continue };
        let Some(swarm_id) = state["swarmId"].as_str().map(str::to_string) else { continue };
        let task: Option<(String, Option<String>)> = tx.query_row(
            "SELECT status, pause_requested_at_ms FROM tasks WHERE id=?1",
            params![task_id], |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional().map_err(internal)?;
        let Some((status, cooperative_pause)) = task else {
            clear_infra_state(tx, &task_id)?;
            continue;
        };
        if matches!(status.as_str(), "completed" | "cancelled" | "failed") {
            clear_infra_state(tx, &task_id)?;
            continue;
        }
        let due = state["retryAtMs"].as_i64();
        if let Some(retry_at) = due {
            if status != "paused" || cooperative_pause.is_some() || retry_at > now_ms {
                continue;
            }
            let swarm_state: String = tx.query_row(
                "SELECT state FROM swarms WHERE id=?1", params![swarm_id], |r| r.get(0),
            ).map_err(internal)?;
            if swarm_state != "running" { continue; }
            tx.execute(
                "UPDATE tasks SET status='ready', updated_at_ms=?1 WHERE id=?2 AND status='paused'",
                params![now_ms, task_id],
            ).map_err(tx_err)?;
            events.push(NewEvent::new("task.infrastructure_retrying", json!({
                "swarmId": swarm_id, "taskId": task_id,
                "infrastructureFailures": state["failures"],
                "reason": state["reasonCode"],
            })));
            schedule_swarm(tx, &swarm_id, now_ms, events)?;
            continue;
        }
        // Permanently blocked task: explicitly pause the remaining project once no
        // active writer/lease could be disturbed. Resume requeues this paused task.
        if status != "paused" || state["pauseNotified"].as_bool() == Some(true) { continue; }
        let swarm: Option<(String,)> = tx.query_row(
            "SELECT state FROM swarms WHERE id=?1", params![swarm_id], |r| Ok((r.get(0)?,)),
        ).optional().map_err(internal)?;
        if swarm.map(|s| s.0).as_deref() != Some("running") { continue; }
        let active_leases: i64 = tx.query_row(
            "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'",
            params![swarm_id], |r| r.get(0),
        ).map_err(internal)?;
        if active_leases > 0 || active_writers(tx, &swarm_id)? || supervised_writers(tx, &swarm_id)? {
            continue;
        }
        let failures = state["failures"].as_i64().unwrap_or(MAX_INFRA_FAILURES);
        let detail = upstream_pause_detail(&swarm_id, &task_id, failures, now_ms);
        tx.execute(
            "UPDATE swarms SET state='paused', pause_requested_at_ms=NULL, \
             pause_deadline_at_ms=NULL, updated_at_ms=?1 WHERE id=?2 AND state='running'",
            params![now_ms, swarm_id],
        ).map_err(tx_err)?;
        store_swarm_pause_detail(tx, &swarm_id, &detail)?;
        events.push(NewEvent::new("swarm.paused", detail));
        state["pauseNotified"] = json!(true);
        store_infra_state(tx, &task_id, &state)?;
    }
    Ok(())
}

/// Edit a task's planning metadata only before anyone is writing it. Running
/// leases/writers are never changed underneath an active Worker.
fn update_task(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let task_id = req_str(object, "taskId")?;
    let row: Option<(String, String, String, String, i64, String)> = tx.query_row(
        "SELECT swarm_id,title,description,risk,priority,status FROM tasks WHERE id=?1",
        params![task_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)),
    ).optional().map_err(internal)?;
    let Some((swarm_id, old_title, old_desc, old_risk, old_priority, status)) = row else { return Err(not_found("task not found")); };
    if matches!(status.as_str(), "completed" | "cancelled" | "in_progress" | "review" | "assigned") {
        return Err(conflict(format!("cannot edit task metadata while task is {status}")));
    }
    let active_lease: i64 = tx.query_row(
        "SELECT COUNT(*) FROM task_leases WHERE task_id=?1 AND status='active'", params![task_id], |r| r.get(0),
    ).map_err(internal)?;
    let active_writer: i64 = tx.query_row(
        "SELECT COUNT(*) FROM task_writers WHERE task_id=?1 AND ended_at_ms IS NULL", params![task_id], |r| r.get(0),
    ).map_err(internal)?;
    if active_lease > 0 || active_writer > 0 {
        return Err(conflict("cannot edit task while a lease or writer is active"));
    }
    let title = match object.get("title") {
        Some(v) => v.as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= 512)
            .ok_or_else(|| invalid("title must be a non-empty string up to 512 bytes"))?.to_string(),
        None => old_title.clone(),
    };
    let description = match object.get("description") {
        Some(v) => v.as_str().filter(|s| s.len() <= 64 * 1024)
            .ok_or_else(|| invalid("description must be a string up to 64 KiB"))?.to_string(),
        None => old_desc.clone(),
    };
    let risk = match object.get("risk") {
        Some(v) => match v.as_str() {
            Some(r @ ("low" | "medium" | "high")) => r.to_string(),
            _ => return Err(invalid("risk must be low, medium or high")),
        },
        None => old_risk.clone(),
    };
    let priority = match object.get("priority") {
        Some(v) => v.as_i64().filter(|p| (-10_000..=10_000).contains(p))
            .ok_or_else(|| invalid("priority must be an integer in -10000..=10000"))?,
        None => old_priority,
    };
    let old_deps: Vec<String> = {
        let mut stmt = tx.prepare("SELECT depends_on_task_id FROM task_dependencies WHERE task_id=?1 ORDER BY depends_on_task_id").map_err(internal)?;
        let mapped = stmt.query_map(params![task_id], |r| r.get::<_, String>(0)).map_err(internal)?
            .collect::<Result<Vec<_>, _>>().map_err(internal)?;
        mapped
    };
    let deps = match object.get("dependsOn") {
        Some(value) => {
            let mut list = string_list(Some(value), "dependsOn")?;
            list.sort(); list.dedup();
            list
        }
        None => old_deps.clone(),
    };
    for dep in &deps {
        if dep == &task_id { return Err(invalid("a task cannot depend on itself")); }
        let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND swarm_id=?2)",
            params![dep, swarm_id], |r| r.get(0)).map_err(internal)?;
        if !exists { return Err(not_found(format!("dependency task {dep} not found in this swarm"))); }
        let cycle: bool = tx.query_row(
            "WITH RECURSIVE reach(id) AS (SELECT ?1 UNION ALL SELECT d.depends_on_task_id FROM task_dependencies d JOIN reach r ON d.task_id=r.id) SELECT EXISTS(SELECT 1 FROM reach WHERE id=?2)",
            params![dep, task_id], |r| r.get(0),
        ).map_err(internal)?;
        if cycle { return Err(conflict("dependency would create a cycle")); }
    }
    let deps_changed = deps != old_deps;
    tx.execute(
        "UPDATE tasks SET title=?1,description=?2,risk=?3,priority=?4,updated_at_ms=?5 WHERE id=?6",
        params![title, description, risk, priority, now_ms, task_id],
    ).map_err(tx_err)?;
    if deps_changed {
        tx.execute("DELETE FROM task_dependencies WHERE task_id=?1", params![task_id]).map_err(tx_err)?;
        for dep in &deps {
            tx.execute("INSERT INTO task_dependencies(task_id,depends_on_task_id) VALUES(?1,?2)",
                params![task_id, dep]).map_err(tx_err)?;
        }
    }
    Ok((json!({"taskId":task_id,"title":title,"risk":risk,"priority":priority,"dependsOn":deps,"updated":true}),
        vec![NewEvent::new("task.updated", json!({
            "swarmId":swarm_id,"taskId":task_id,
            "changedBy":opt_str(object,"changedBy").unwrap_or("user"),
            "fields":{
                "title": title != old_title,"description": description != old_desc,
                "risk": risk != old_risk,"priority": priority != old_priority,
                "dependencies": deps_changed
            },
            "dependsOn": deps,
        }))]))
}

fn fail_task(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let lease_id = req_str(object, "leaseId")?;
    let token = object
        .get("fencingToken")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("fencingToken must be an integer"))?;
    let reason = opt_str(object, "reason").unwrap_or("worker reported failure");
    let lease = validate_lease(tx, lease_id, token, now_ms)?;
    clear_infra_state(tx, &lease.task_id)?;
    let max_attempts: i64 = tx
        .query_row(
            "SELECT COALESCE(t.max_attempts, s.max_attempts) FROM tasks t JOIN swarms s ON s.id=t.swarm_id WHERE t.id=?1",
            params![lease.task_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let normalize = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let current_signature = normalize(reason);
    let previous_reasons: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT json_extract(evidence_json,'$.reason') FROM task_attempts \
             WHERE task_id=?1 AND result='failed' AND evidence_json!='' ORDER BY attempt DESC,id DESC LIMIT 10",
        ).map_err(internal)?;
        let mapped = stmt.query_map(params![lease.task_id], |r| r.get::<_, Option<String>>(0))
            .map_err(internal)?.filter_map(|r| r.ok().flatten()).collect();
        mapped
    };
    let same_consecutive = previous_reasons.iter()
        .take_while(|r| normalize(r) == current_signature).count() + 1;
    let breaker = same_consecutive >= 3 && lease.attempt < max_attempts;
    end_lease(tx, &lease.lease_id, "released", now_ms)?;
    tx.execute(
        "UPDATE task_attempts SET ended_at_ms=?1, result='failed', evidence_json=?2 \
         WHERE task_id=?3 AND attempt=?4",
        params![
            now_ms,
            json!({"reason": reason}).to_string(),
            lease.task_id,
            lease.attempt
        ],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarm_members SET status='idle', updated_at_ms=?1 WHERE id=?2",
        params![now_ms, lease.member_id],
    )
    .map_err(tx_err)?;
    let exhausted = lease.attempt >= max_attempts || breaker;
    let effective_max = if breaker { lease.attempt } else { max_attempts };
    let status = if exhausted { "paused" } else { "rework" };
    if breaker {
        // Make explicit retry the only way past the breaker; never silently add attempts.
        tx.execute(
            "UPDATE tasks SET max_attempts=?1 WHERE id=?2",
            params![effective_max, lease.task_id],
        ).map_err(tx_err)?;
    }
    tx.execute(
        "UPDATE tasks SET status=?1, lease_id=NULL, assignee_member_id=NULL, updated_at_ms=?2 WHERE id=?3",
        params![status, now_ms, lease.task_id],
    )
    .map_err(tx_err)?;
    let mut events = vec![NewEvent::new(
        "task.failed",
        json!({
            "swarmId": lease.swarm_id,
            "taskId": lease.task_id,
            "memberId": lease.member_id,
            "attempt": lease.attempt,
            "reason": reason,
            "exhausted": exhausted,
            "failureBreakerTripped": breaker,
        }),
    )];
    if breaker {
        events.push(NewEvent::new("task.repeated_failure", json!({
            "swarmId": lease.swarm_id,
            "taskId": lease.task_id,
            "memberId": lease.member_id,
            "attempt": lease.attempt,
            "occurrences": same_consecutive,
            "reasonPreview": reason.chars().take(300).collect::<String>(),
            "actionRequired": "task.retry",
            "stoppedAutomaticRetries": true,
            "originalMaxAttempts": max_attempts,
            "preservedAttemptLimit": lease.attempt,
        })));
    }
    invalidate_task_acceptance(
        tx,
        &lease.swarm_id,
        &lease.task_id,
        "task_failed",
        now_ms,
        &mut events,
    )?;
    if exhausted {
        events.push(NewEvent::new(
            "task.attempts_exhausted",
            json!({
                "swarmId": lease.swarm_id,
                "taskId": lease.task_id,
                "attempts": lease.attempt,
                "maxAttempts": effective_max,
                "failureBreakerTripped": breaker,
            }),
        ));
        maybe_pause_exhausted_swarm(tx, &lease.swarm_id, now_ms, &mut events)?;
    } else {
        schedule_swarm(tx, &lease.swarm_id, now_ms, &mut events)?;
    }
    Ok((
        json!({ "taskId": lease.task_id, "status": status, "exhausted": exhausted }),
        events,
    ))
}

fn review_task(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let task_id = req_str(object, "taskId")?;
    let reviewer_id = req_str(object, "reviewerMemberId")?;
    let approved = object
        .get("approved")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid("approved must be a boolean"))?;
    let evidence = object.get("evidence").cloned().unwrap_or_else(|| json!({}));
    let row: Option<(String, String, String, Option<String>, i64, i64)> = tx
        .query_row(
            "SELECT swarm_id,status,risk,assignee_member_id,attempt,COALESCE(max_attempts,0) FROM tasks WHERE id=?1",
            params![task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((swarm_id, status, risk, assignee, attempt, task_max_attempts)) = row else {
        return Err(not_found("task not found"));
    };
    if status != "review" {
        return Err(conflict("task is not awaiting review"));
    }
    if assignee.as_deref() == Some(reviewer_id) {
        return Err(conflict(
            "implementer cannot independently review their own work",
        ));
    }
    let reviewer_info: Option<(String, String)> = tx
        .query_row(
            "SELECT role,capabilities_json FROM swarm_members WHERE id=?1 AND swarm_id=?2",
            params![reviewer_id, swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((reviewer_role, reviewer_caps_json)) = reviewer_info else {
        return Err(not_found("reviewer member not found in swarm"));
    };
    let reviewer_caps: Vec<String> = serde_json::from_str(&reviewer_caps_json).unwrap_or_default();
    let fenced_review_writer: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_writers WHERE task_id=?1 AND member_id=?2 \
             AND kind='review' AND ended_at_ms IS NULL",
            params![task_id, reviewer_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if risk == "high" && reviewer_role == "implementer" {
        return Err(conflict(
            "high-risk tasks require an independent reviewer/evaluator member",
        ));
    }
    let can_review = matches!(reviewer_role.as_str(), "reviewer" | "evaluator")
        || reviewer_caps.iter().any(|cap| cap == "review");
    if !can_review && fenced_review_writer == 0 {
        return Err(conflict(
            "reviewer needs review capability, a reviewer/evaluator role, or a fenced review writer",
        ));
    }
    if reviewer_role == "implementer"
        && !reviewer_caps.iter().any(|cap| cap == "review")
        && fenced_review_writer == 0
    {
        return Err(conflict(
            "implementer cannot independently review their own work",
        ));
    }
    tx.execute(
        "UPDATE task_attempts SET evidence_json=?1 WHERE task_id=?2 AND attempt=?3",
        params![evidence.to_string(), task_id, attempt],
    )
    .map_err(tx_err)?;
    let mut events = vec![NewEvent::new(
        if approved {
            "task.reviewed"
        } else {
            "task.rework_required"
        },
        json!({
            "swarmId": swarm_id,
            "taskId": task_id,
            "reviewerMemberId": reviewer_id,
            "approved": approved,
            "risk": risk,
            "evidence": evidence,
        }),
    )];
    if !approved {
        invalidate_task_acceptance(
            tx,
            &swarm_id,
            task_id,
            "review_rejected",
            now_ms,
            &mut events,
        )?;
    }
    if approved {
        clear_infra_state(tx, task_id)?;
        tx.execute(
            "UPDATE tasks SET status='completed', review_passed=1, reviewed_by=?1, updated_at_ms=?2 WHERE id=?3",
            params![reviewer_id, now_ms, task_id],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "task.completed",
            json!({ "swarmId": swarm_id, "taskId": task_id, "reviewedBy": reviewer_id }),
        ));
        let branch: Option<String> = tx
            .query_row(
                "SELECT branch FROM tasks WHERE id=?1",
                params![task_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?
            .flatten();
        if let Some(branch) = branch {
            let queue_id: i64 = tx
                .query_row(
                    "INSERT INTO integration_queue(swarm_id,task_id,branch,status,created_at_ms,updated_at_ms) \
                     VALUES(?1,?2,?3,'queued',?4,?4) RETURNING id",
                    params![swarm_id, task_id, branch, now_ms],
                    |r| r.get(0),
                )
                .map_err(tx_err)?;
            events.push(NewEvent::new(
                "integration.queued",
                json!({ "swarmId": swarm_id, "taskId": task_id, "queueId": queue_id, "branch": branch }),
            ));
        }
        schedule_swarm(tx, &swarm_id, now_ms, &mut events)?;
        check_swarm_completion(tx, &swarm_id, now_ms, &mut events)?;
        Ok((json!({ "taskId": task_id, "status": "completed" }), events))
    } else {
        let max_attempts: i64 = if task_max_attempts > 0 {
            task_max_attempts
        } else {
            tx.query_row(
                "SELECT max_attempts FROM swarms WHERE id=?1",
                params![swarm_id],
                |r| r.get(0),
            )
            .map_err(internal)?
        };
        let exhausted = attempt >= max_attempts;
        let new_status = if exhausted { "paused" } else { "rework" };
        tx.execute(
            "UPDATE tasks SET status=?1, review_passed=0, assignee_member_id=NULL, updated_at_ms=?2 WHERE id=?3",
            params![new_status, now_ms, task_id],
        )
        .map_err(tx_err)?;
        if !exhausted {
            schedule_swarm(tx, &swarm_id, now_ms, &mut events)?;
        } else {
            events.push(NewEvent::new(
                "task.attempts_exhausted",
                json!({ "swarmId": swarm_id, "taskId": task_id, "attempts": attempt, "maxAttempts": max_attempts }),
            ));
            maybe_pause_exhausted_swarm(tx, &swarm_id, now_ms, &mut events)?;
        }
        Ok((
            json!({ "taskId": task_id, "status": new_status, "exhausted": exhausted }),
            events,
        ))
    }
}

fn release_task(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let lease_id = req_str(object, "leaseId")?;
    let token = object
        .get("fencingToken")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("fencingToken must be an integer"))?;
    let lease = validate_lease(tx, lease_id, token, now_ms)?;
    end_lease(tx, &lease.lease_id, "released", now_ms)?;
    tx.execute(
        "UPDATE tasks SET status='rework', assignee_member_id=NULL, lease_id=NULL, updated_at_ms=?1 WHERE id=?2",
        params![now_ms, lease.task_id],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarm_members SET status='idle', updated_at_ms=?1 WHERE id=?2",
        params![now_ms, lease.member_id],
    )
    .map_err(tx_err)?;
    let mut events = vec![NewEvent::new(
        "task.released",
        json!({
            "swarmId": lease.swarm_id,
            "taskId": lease.task_id,
            "memberId": lease.member_id,
            "leaseId": lease.lease_id,
        }),
    )];
    invalidate_task_acceptance(
        tx,
        &lease.swarm_id,
        &lease.task_id,
        "task_released",
        now_ms,
        &mut events,
    )?;
    schedule_swarm(tx, &lease.swarm_id, now_ms, &mut events)?;
    Ok((
        json!({ "taskId": lease.task_id, "status": "rework" }),
        events,
    ))
}

fn takeover_task(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let task_id = req_str(object, "taskId")?;
    let to_member = req_str(object, "toMemberId")?;
    let authorized_by = opt_str(object, "authorizedBy").unwrap_or("user");
    let row: Option<(
        String,
        String,
        Option<String>,
        String,
        String,
        i64,
        i64,
        Option<String>,
        String,
    )> = tx
        .query_row(
            "SELECT t.swarm_id,t.status,t.assignee_member_id,l.lease_id,l.member_id,l.fencing_token,\
             l.attempt,l.workspace,t.required_capabilities_json FROM tasks t JOIN task_leases l \
             ON l.task_id=t.id AND l.status='active' WHERE t.id=?1",
            params![task_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            },
        )
        .optional()
        .map_err(internal)?;
    let Some((
        swarm_id,
        status,
        _assignee,
        old_lease_id,
        old_member,
        old_token,
        attempt,
        workspace,
        required_caps_json,
    )) = row
    else {
        return Err(conflict("task has no active lease to take over"));
    };
    let (swarm_state_value, ..) = swarm_state(tx, &swarm_id)?;
    if !matches!(swarm_state_value.as_str(), "running" | "created") {
        return Err(conflict(format!(
            "cannot take over task while swarm is {swarm_state_value}"
        )));
    }
    if active_writer_on_task(tx, task_id)? {
        return Err(conflict(
            "task has a registered writer until its process stop is confirmed",
        ));
    }
    if !matches!(status.as_str(), "assigned" | "in_progress" | "blocked") {
        return Err(conflict(format!(
            "task in status {status} cannot be taken over"
        )));
    }
    if old_member == to_member {
        return Err(conflict("member already owns the task lease"));
    }
    let exists: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM swarm_members WHERE id=?1 AND swarm_id=?2",
            params![to_member, swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if exists == 0 {
        return Err(not_found("target member not found in swarm"));
    }
    // Safe handoff order: any published handoff for this task must be the latest version,
    // addressed to the takeover target, and explicitly acknowledged before the lease moves.
    let latest_handoff: Option<(String, String, Option<i64>, i64)> = tx
        .query_row(
            "SELECT id,to_member_id,acknowledged_at_ms,version FROM handoff_packages \
             WHERE task_id=?1 ORDER BY version DESC LIMIT 1",
            params![task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(internal)?;
    if let Some((handoff_id, to_member_id, acknowledged_at_ms, version)) = latest_handoff {
        if to_member_id != to_member {
            return Err(conflict(format!(
                "latest handoff {handoff_id} (v{version}) is addressed to another member"
            )));
        }
        if acknowledged_at_ms.is_none() {
            return Err(conflict(format!(
                "latest handoff {handoff_id} (v{version}) must be acknowledged before lease transfer"
            )));
        }
    }
    let target_caps_json: String = tx
        .query_row(
            "SELECT capabilities_json FROM swarm_members WHERE id=?1",
            params![to_member],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let target_caps: Vec<String> = serde_json::from_str(&target_caps_json).unwrap_or_default();
    let required_caps: Vec<String> = serde_json::from_str(&required_caps_json).unwrap_or_default();
    let missing: Vec<&String> = required_caps
        .iter()
        .filter(|required| !target_caps.iter().any(|cap| cap == *required || cap == "*"))
        .collect();
    if !missing.is_empty() {
        return Err(conflict(format!(
            "target member lacks required capabilities: {:?}",
            missing
        )));
    }
    let busy: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE member_id=?1 AND status='active'",
            params![to_member],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if busy > 0 {
        return Err(conflict("target member already holds an active lease"));
    }
    tx.execute(
        "UPDATE task_leases SET status='revoked', ended_at_ms=?1 WHERE lease_id=?2",
        params![now_ms, old_lease_id],
    )
    .map_err(tx_err)?;
    let max_token: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(fencing_token),0) FROM task_leases WHERE task_id=?1",
            params![task_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let new_token = max_token.max(old_token) + 1;
    let new_lease_id = format!("lease-{}", uuid_v4());
    let expires_at_ms = now_ms + DEFAULT_LEASE_TTL_MS;
    tx.execute(
        "INSERT INTO task_leases(lease_id,task_id,swarm_id,member_id,attempt,fencing_token,\
         expires_at_ms,workspace,status,created_at_ms,runtime_epoch) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'active',?9,?10)",
        params![
            new_lease_id,
            task_id,
            swarm_id,
            to_member,
            attempt,
            new_token,
            expires_at_ms,
            workspace,
            now_ms,
            runtime_lease_epoch(tx)
        ],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE tasks SET status='assigned', assignee_member_id=?1, lease_id=?2, updated_at_ms=?3 WHERE id=?4",
        params![to_member, new_lease_id, now_ms, task_id],
    )
    .map_err(tx_err)?;
    let old_still_busy: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE member_id=?1 AND status='active'",
            params![old_member],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if old_still_busy == 0 {
        tx.execute(
            "UPDATE swarm_members SET status='idle', updated_at_ms=?1 WHERE id=?2 AND status='busy'",
            params![now_ms, old_member],
        )
        .map_err(tx_err)?;
    }
    tx.execute(
        "UPDATE swarm_members SET status='busy', updated_at_ms=?1 WHERE id=?2",
        params![now_ms, to_member],
    )
    .map_err(tx_err)?;
    let events = vec![
        NewEvent::new(
            "task.takeover",
            json!({
                "swarmId": swarm_id,
                "taskId": task_id,
                "fromMemberId": old_member,
                "toMemberId": to_member,
                "oldLeaseId": old_lease_id,
                "newLeaseId": new_lease_id,
                "authorizedBy": authorized_by,
                "fencingToken": new_token,
            }),
        ),
        NewEvent::new(
            "lease.transferred",
            json!({
                "swarmId": swarm_id,
                "taskId": task_id,
                "fromMemberId": old_member,
                "toMemberId": to_member,
                "fromLeaseId": old_lease_id,
                "toLeaseId": new_lease_id,
                "authorizedBy": authorized_by,
                "fencingToken": new_token,
            }),
        ),
    ];
    Ok((
        json!({
            "taskId": task_id,
            "status": "assigned",
            "assigneeMemberId": to_member,
            "leaseId": new_lease_id,
            "fencingToken": new_token,
            "expiresAtMs": expires_at_ms,
            "previousLeaseId": old_lease_id,
        }),
        events,
    ))
}

// Use the journal, not member.process_id: the latter is set asynchronously after spawn.
fn supervised_writers(tx: &Transaction<'_>, swarm_id: &str) -> Result<bool, RpcError> {
    tx.query_row(
        "WITH RECURSIVE tree(id) AS (SELECT ?1 UNION ALL SELECT s.id FROM swarms s
         JOIN tree ON s.parent_swarm_id=tree.id)
         SELECT EXISTS(SELECT 1 FROM supervised_processes p JOIN swarm_members m ON m.id=p.owner_id
         JOIN tree ON tree.id=m.swarm_id WHERE p.owner_kind='swarm_member' AND p.state IN ('starting','running'))",
        params![swarm_id], |r| r.get(0),
    ).map_err(internal)
}

// Only persist the allowlisted audit fields, never the request body. Labels
// supplied by a local client are attribution, not an authorization principal.
fn pause_swarm(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let field = |key: &str, fallback: &str, max: usize| -> Result<String, RpcError> {
        let s = opt_str(object, key).unwrap_or("").trim();
        if s.chars().any(char::is_control) || s.chars().count() > max {
            return Err(invalid(format!("{key} must be a single line of at most {max} characters")));
        }
        Ok(if s.is_empty() { fallback } else { s }.to_owned())
    };
    let mut detail = json!({
        "pauseId": uuid_v4(), "requestedAtMs":now_ms,
        "requestedBy":field("requestedBy", "unknown", 160)?,
        "source":field("source", "rpc", 64)?,
        "reason":field("reason", "unspecified", 512)?,
        "sessionId":field("sessionId", "", 128)?,
        "transport":if params["_dashboard"] == true { "dashboard" } else { "ipc" },
    });
    let (mut result, mut events) = apply_pause(tx, params, now_ms)?;
    result["pauseId"] = detail["pauseId"].clone();
    for event in &mut events {
        if !matches!(event.kind.as_str(), "swarm.pause_requested" | "swarm.paused") { continue; }
        detail["cascadedFrom"] = event.payload["cascadedFrom"].clone();
        let id = event.payload["swarmId"].as_str().unwrap();
        detail["swarmId"] = json!(id);
        store_swarm_pause_detail(tx, id, &detail)?;
        event.payload.as_object_mut().unwrap().extend(detail.as_object().unwrap().clone());
    }
    Ok((result, events))
}

fn apply_pause(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let (state, ..) = swarm_state(tx, swarm_id)?;
    if !matches!(state.as_str(), "running" | "created" | "pause_requested") {
        return Err(conflict(format!("cannot pause swarm in state {state}")));
    }
    let grace_ms = opt_i64(object, "graceMs", 0)?;
    if !(0..=86_400_000).contains(&grace_ms) {
        return Err(invalid("graceMs must be in 0..=86400000"));
    }
    if grace_ms > 0 || supervised_writers(tx, swarm_id)? || active_writers(tx, swarm_id)? {
        let deadline_at_ms = now_ms + grace_ms;
        let mut ids = vec![swarm_id.to_string()];
        ids.extend(descendant_swarm_ids(tx, swarm_id)?);
        let mut events = Vec::new();
        let mut cascaded = Vec::new();
        for id in &ids {
            let current_state: String = tx
                .query_row("SELECT state FROM swarms WHERE id=?1", params![id], |r| {
                    r.get(0)
                })
                .map_err(internal)?;
            if !matches!(
                current_state.as_str(),
                "running" | "created" | "pause_requested"
            ) {
                continue;
            }
            tx.execute(
                "UPDATE swarms SET state='pause_requested', \
                 pause_requested_at_ms=COALESCE(pause_requested_at_ms,?1), \
                 pause_deadline_at_ms=?2, updated_at_ms=?1 WHERE id=?3",
                params![now_ms, deadline_at_ms, id],
            )
            .map_err(tx_err)?;
            // Remember only processes alive at the start of this pause. The
            // engine validates the exact native loop shape before restoring it.
            if current_state != "pause_requested" {
                tx.execute(
                    "INSERT OR REPLACE INTO runtime_meta(key,value)
                     SELECT 'paused_worker:' || m.id, p.id FROM swarm_members m
                     JOIN supervised_processes p ON p.owner_id=m.id AND p.owner_kind='swarm_member'
                     WHERE m.swarm_id=?1 AND m.node_id IS NULL AND m.status IN ('idle','busy')
                     AND p.state IN ('starting','running')",
                    params![id],
                ).map_err(tx_err)?;
            }
            if id != swarm_id {
                cascaded.push(id.clone());
            }
            events.push(NewEvent::new(
                "swarm.pause_requested",
                json!({
                    "swarmId": id,
                    "revokedLeases": 0,
                    "cooperative": true,
                    "graceMs": grace_ms,
                    "deadlineAtMs": deadline_at_ms,
                    "cascadedFrom": if id == swarm_id { Value::Null } else { json!(swarm_id) },
                }),
            ));
        }
        return Ok((
            json!({
                "swarmId": swarm_id,
                "state": "pause_requested",
                "revokedLeases": 0,
                "graceMs": grace_ms,
                "deadlineAtMs": deadline_at_ms,
                "supervisedStopRequired": supervised_writers(tx, swarm_id)?,
                "cascadedSwarmIds": cascaded,
            }),
            events,
        ));
    }
    let revisions: i64 = tx
        .execute(
            "UPDATE task_leases SET status='revoked', ended_at_ms=?1 WHERE swarm_id=?2 AND status='active'",
            params![now_ms, swarm_id],
        )
        .map_err(tx_err)? as i64;
    tx.execute(
        "UPDATE tasks SET status='paused', lease_id=NULL, updated_at_ms=?1 \
         WHERE swarm_id=?2 AND status IN ('assigned','in_progress','review','blocked','ready','rework')",
        params![now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarm_members SET status='paused', updated_at_ms=?1 WHERE swarm_id=?2 AND status='busy'",
        params![now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarms SET state='paused', updated_at_ms=?1 WHERE id=?2",
        params![now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    let mut events = vec![
        NewEvent::new(
            "swarm.pause_requested",
            json!({ "swarmId": swarm_id, "revokedLeases": revisions }),
        ),
        NewEvent::new(
            "swarm.paused",
            json!({ "swarmId": swarm_id, "revokedLeases": revisions }),
        ),
    ];
    let mut total_revisions = revisions;
    let mut cascaded = Vec::new();
    for child_id in descendant_swarm_ids(tx, swarm_id)? {
        let child_state: String = tx
            .query_row(
                "SELECT state FROM swarms WHERE id=?1",
                params![child_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if !matches!(
            child_state.as_str(),
            "running" | "created" | "pause_requested"
        ) {
            continue;
        }
        let revoked: i64 = tx
            .execute(
                "UPDATE task_leases SET status='revoked', ended_at_ms=?1 WHERE swarm_id=?2 AND status='active'",
                params![now_ms, child_id],
            )
            .map_err(tx_err)? as i64;
        tx.execute(
            "UPDATE tasks SET status='paused', lease_id=NULL, updated_at_ms=?1 \
             WHERE swarm_id=?2 AND status IN ('assigned','in_progress','review','blocked','ready','rework')",
            params![now_ms, child_id],
        )
        .map_err(tx_err)?;
        tx.execute(
            "UPDATE swarm_members SET status='paused', updated_at_ms=?1 WHERE swarm_id=?2 AND status='busy'",
            params![now_ms, child_id],
        )
        .map_err(tx_err)?;
        tx.execute(
            "UPDATE swarms SET state='paused', updated_at_ms=?1 WHERE id=?2",
            params![now_ms, child_id],
        )
        .map_err(tx_err)?;
        total_revisions += revoked;
        cascaded.push(child_id.clone());
        events.push(NewEvent::new(
            "swarm.paused",
            json!({
                "swarmId": child_id,
                "revokedLeases": revoked,
                "cascadedFrom": swarm_id,
            }),
        ));
    }
    Ok((
        json!({
            "swarmId": swarm_id,
            "state": "paused",
            "revokedLeases": total_revisions,
            "cascadedSwarmIds": cascaded,
        }),
        events,
    ))
}

fn requeue_resumable_paused_tasks(
    tx: &Transaction<'_>,
    swarm_id: &str,
    now_ms: i64,
) -> Result<u64, RpcError> {
    let (swarm_budget, swarm_spent, swarm_max_attempts): (f64, f64, i64) = tx
        .query_row(
            "SELECT budget_cny,spent_cny,max_attempts FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(internal)?;
    // Only tasks paused by the Swarm pause itself become pending again. Retry-exhausted
    // tasks, hard-budget-exhausted tasks and tasks awaiting a cooperative pause ack stay
    // exactly as they are: resuming must not grant retries or mutate budgets implicitly.
    let changed = tx
        .execute(
            "UPDATE tasks SET status='pending', assignee_member_id=NULL, lease_id=NULL, updated_at_ms=?1 \
             WHERE swarm_id=?2 AND status='paused' AND pause_requested_at_ms IS NULL \
               AND attempt < COALESCE(max_attempts, ?3) \
               AND (budget_cny <= 0 OR spent_cny < budget_cny - 1e-9) \
               AND (?4 <= 0 OR ?5 < ?4 - 1e-9)",
            params![
                now_ms,
                swarm_id,
                swarm_max_attempts,
                swarm_budget,
                swarm_spent
            ],
        )
        .map_err(tx_err)?;
    Ok(changed as u64)
}

fn resume_swarm(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let (state, ..) = swarm_state(tx, swarm_id)?;
    if let Some(reason) = delegation_block_reason(tx, swarm_id, now_ms)? {
        return Err(conflict(reason));
    }
    if has_non_running_ancestor(tx, swarm_id)? {
        return Err(conflict("an ancestor swarm is paused or terminal"));
    }
    if supervised_writers(tx, swarm_id)? || active_writers(tx, swarm_id)? {
        return Err(conflict(
            "cannot resume until supervised workers and registered writers have stopped",
        ));
    }
    if state == "running" {
        return Ok((
            json!({
                "swarmId": swarm_id,
                "state": "running",
                "alreadyRunning": true,
                "cascadedSwarmIds": [],
            }),
            Vec::new(),
        ));
    }
    if state == "paused" && swarm_paused_for_exhausted(tx, swarm_id)?
        && !retry_exhausted_task_ids(tx, swarm_id)?.is_empty()
        && !swarm_has_progressable_work(tx, swarm_id)?
    {
        return Err(conflict("Retries exhausted; fix the cause and use task.retry for a blocked task before resuming"));
    }
    if state == "pause_requested" {
        // Cancel a cooperative pause request; existing leases stay valid because the old worker
        // was never told the swarm reached `paused`.
        let mut resumed = vec![swarm_id.to_string()];
        for child_id in descendant_swarm_ids(tx, swarm_id)? {
            let row: (String, Option<i64>) = tx
                .query_row(
                    "SELECT state,pause_requested_at_ms FROM swarms WHERE id=?1",
                    params![child_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(internal)?;
            if (row.0 == "pause_requested" || (row.0 == "paused" && row.1.is_some()))
                && delegation_block_reason(tx, &child_id, now_ms)?.is_none()
            {
                resumed.push(child_id);
            }
        }
        for resumed_id in &resumed {
            tx.execute(
                "UPDATE swarms SET state='running', pause_requested_at_ms=NULL, \
                 pause_deadline_at_ms=NULL, updated_at_ms=?1 WHERE id=?2",
                params![now_ms, resumed_id],
            )
            .map_err(tx_err)?;
            clear_swarm_pause_detail(tx, resumed_id)?;
            tx.execute(
                "UPDATE swarm_members SET status='idle', updated_at_ms=?1 \
                 WHERE swarm_id=?2 AND status='paused'",
                params![now_ms, resumed_id],
            )
            .map_err(tx_err)?;
            requeue_resumable_paused_tasks(tx, resumed_id, now_ms)?;
        }
        let mut events = Vec::new();
        for resumed_id in &resumed {
            if resumed_id == swarm_id {
                events.push(NewEvent::new(
                    "swarm.pause_cancelled",
                    json!({ "swarmId": resumed_id, "cancelledAtMs": now_ms }),
                ));
            }
            events.push(NewEvent::new(
                "swarm.resumed",
                json!({
                    "swarmId": resumed_id,
                    "cascadedFrom": if resumed_id == swarm_id { Value::Null } else { json!(swarm_id) },
                    "cancelledPauseRequest": true,
                }),
            ));
        }
        for resumed_id in &resumed {
            schedule_swarm(tx, resumed_id, now_ms, &mut events)?;
        }
        return Ok((
            json!({
                "swarmId": swarm_id,
                "state": "running",
                "cancelledPauseRequest": true,
                "cascadedSwarmIds": resumed.iter().skip(1).collect::<Vec<_>>(),
            }),
            events,
        ));
    }
    if state != "paused" {
        return Err(conflict(format!("swarm is {state}, not paused")));
    }
    let mut resumed = vec![swarm_id.to_string()];
    let descendants = descendant_swarm_ids(tx, swarm_id)?;
    for child_id in descendants {
        let child_state: String = tx
            .query_row(
                "SELECT state FROM swarms WHERE id=?1",
                params![child_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if child_state == "paused" && delegation_block_reason(tx, &child_id, now_ms)?.is_none() {
            resumed.push(child_id);
        }
    }
    for resumed_id in &resumed {
        tx.execute(
            "UPDATE swarms SET state='running', pause_requested_at_ms=NULL, \
             pause_deadline_at_ms=NULL, updated_at_ms=?1 WHERE id=?2",
            params![now_ms, resumed_id],
        )
        .map_err(tx_err)?;
        clear_swarm_pause_detail(tx, resumed_id)?;
        tx.execute(
            "UPDATE swarm_members SET status='idle', updated_at_ms=?1 WHERE swarm_id=?2 AND status='paused'",
            params![now_ms, resumed_id],
        )
        .map_err(tx_err)?;
        requeue_resumable_paused_tasks(tx, resumed_id, now_ms)?;
    }
    let mut events = Vec::new();
    for resumed_id in &resumed {
        let payload = if resumed_id == swarm_id {
            json!({ "swarmId": resumed_id })
        } else {
            json!({ "swarmId": resumed_id, "cascadedFrom": swarm_id })
        };
        events.push(NewEvent::new("swarm.resumed", payload));
    }
    for resumed_id in &resumed {
        schedule_swarm(tx, resumed_id, now_ms, &mut events)?;
    }
    Ok((
        json!({
            "swarmId": swarm_id,
            "state": "running",
            "cascadedSwarmIds": resumed.iter().skip(1).collect::<Vec<_>>(),
        }),
        events,
    ))
}

fn finalize_cooperative_pause(
    tx: &Transaction<'_>,
    swarm_id: &str,
    now_ms: i64,
    timed_out: bool,
    events: &mut Vec<NewEvent>,
) -> Result<i64, RpcError> {
    let revoked = if timed_out {
        tx.execute(
            "UPDATE task_leases SET status='revoked', ended_at_ms=?1 \
             WHERE swarm_id=?2 AND status='active'",
            params![now_ms, swarm_id],
        )
        .map_err(tx_err)? as i64
    } else {
        0
    };
    tx.execute(
        "UPDATE tasks SET status='paused', lease_id=NULL, assignee_member_id=NULL, updated_at_ms=?1 \
         WHERE swarm_id=?2 AND status IN ('assigned','in_progress','review','blocked','ready','rework')",
        params![now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarm_members SET status='paused', updated_at_ms=?1 \
         WHERE swarm_id=?2 AND status='busy'",
        params![now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarms SET state='paused', updated_at_ms=?1 \
         WHERE id=?2 AND state='pause_requested'",
        params![now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    let first_pause_event = events.len();
    if timed_out {
        events.push(NewEvent::new(
            "swarm.pause_timeout",
            json!({
                "swarmId": swarm_id,
                "revokedLeases": revoked,
                "timedOutAtMs": now_ms,
                "policy": "grace window elapsed; active leases revoked before marking paused",
            }),
        ));
    }
    events.push(NewEvent::new(
        "swarm.paused",
        json!({
            "swarmId": swarm_id,
            "revokedLeases": revoked,
            "cooperative": true,
            "timedOut": timed_out,
            "allAcknowledged": !timed_out,
        }),
    ));
    if let Some(Value::Object(detail)) = load_swarm_pause_detail(tx, swarm_id)? {
        for event in &mut events[first_pause_event..] {
            event.payload.as_object_mut().unwrap().extend(detail.clone());
        }
    }
    Ok(revoked)
}

fn pause_ack(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let lease_id = req_str(object, "leaseId")?;
    let token = object
        .get("fencingToken")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("fencingToken must be an integer"))?;
    let lease = validate_control_lease(tx, lease_id, token, now_ms)?;
    let swarm_state_name: String = tx
        .query_row(
            "SELECT state FROM swarms WHERE id=?1",
            params![lease.swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let task_pause_requested: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE id=?1 AND pause_requested_at_ms IS NOT NULL",
            params![lease.task_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if swarm_state_name != "pause_requested" && task_pause_requested == 0 {
        return Err(conflict(format!(
            "swarm is {swarm_state_name}, not pause_requested"
        )));
    }
    let note = opt_str(object, "note").unwrap_or("");
    end_lease(tx, &lease.lease_id, "released", now_ms)?;
    tx.execute(
        "UPDATE tasks SET status='paused', pause_requested_at_ms=CASE WHEN EXISTS \
         (SELECT 1 FROM task_interrupts WHERE task_id=?2) THEN pause_requested_at_ms END, \
         lease_id=NULL, assignee_member_id=NULL, updated_at_ms=?1 WHERE id=?2",
        params![now_ms, lease.task_id],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarm_members SET status=CASE WHEN ?4='pause_requested' THEN 'paused' ELSE 'idle' END, \
         updated_at_ms=?1 WHERE id=?2 AND swarm_id=?3 AND status='busy'",
        params![now_ms, lease.member_id, lease.swarm_id, swarm_state_name],
    )
    .map_err(tx_err)?;
    let mut events = vec![
        NewEvent::new(
            "lease.pause_acknowledged",
            json!({
                "swarmId": lease.swarm_id,
                "taskId": lease.task_id,
                "memberId": lease.member_id,
                "leaseId": lease.lease_id,
                "attempt": lease.attempt,
                "note": note,
                "acknowledgedAtMs": now_ms,
            }),
        ),
        NewEvent::new(
            "task.paused",
            json!({
                "swarmId": lease.swarm_id,
                "taskId": lease.task_id,
                "memberId": lease.member_id,
                "reason": "pause_requested_ack",
                "workspaceRetained": true,
            }),
        ),
    ];
    let remaining_active: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'",
            params![lease.swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let mut swarm_state_value = swarm_state_name.clone();
    if swarm_state_name != "pause_requested" {
        interrupt::advance(tx, &lease.task_id, now_ms, &mut events)?;
    } else if remaining_active == 0
        && !supervised_writers(tx, &lease.swarm_id)?
        && !active_writers(tx, &lease.swarm_id)?
    {
        finalize_cooperative_pause(tx, &lease.swarm_id, now_ms, false, &mut events)?;
        swarm_state_value = "paused".to_string();
    } else if remaining_active == 0 {
        // Keep the swarm in pause_requested until Engine observes the supervised
        // process's terminal journal state; lease acknowledgement alone is insufficient.
        swarm_state_value = "pause_requested".to_string();
    }
    Ok((
        json!({
            "swarmId": lease.swarm_id,
            "taskId": lease.task_id,
            "leaseId": lease.lease_id,
            "acknowledged": true,
            "swarmState": swarm_state_value,
            "remainingActiveLeases": remaining_active,
        }),
        events,
    ))
}

fn cancel_swarm(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let (state, ..) = swarm_state(tx, swarm_id)?;
    if matches!(state.as_str(), "completed" | "cancelled") {
        return Err(conflict(format!("swarm is already {state}")));
    }
    tx.execute(
        "UPDATE task_leases SET status='revoked', ended_at_ms=?1 WHERE swarm_id=?2 AND status='active'",
        params![now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE tasks SET status='cancelled', lease_id=NULL, updated_at_ms=?1 \
         WHERE swarm_id=?2 AND status NOT IN ('completed','cancelled')",
        params![now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarm_members SET status='stopped', updated_at_ms=?1 WHERE swarm_id=?2 AND status != 'stopped'",
        params![now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarms SET state='cancelled', updated_at_ms=?1 WHERE id=?2",
        params![now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    let events = vec![NewEvent::new(
        "swarm.cancelled",
        json!({ "swarmId": swarm_id }),
    )];
    Ok((json!({ "swarmId": swarm_id, "state": "cancelled" }), events))
}

fn set_swarm_max_attempts(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let requested = object
        .get("maxAttempts")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("maxAttempts must be an integer"))?;
    if !(1..=100).contains(&requested) {
        return Err(invalid("maxAttempts must be in 1..=100"));
    }
    let (state, _, _, _, _, before) = swarm_state(tx, swarm_id)?;
    if matches!(state.as_str(), "completed" | "cancelled" | "failed") {
        return Err(conflict(format!(
            "cannot adjust attempts for swarm in state {state}"
        )));
    }
    let max_override: Option<i64> = tx
        .query_row(
            "SELECT MAX(max_attempts) FROM tasks WHERE swarm_id=?1 AND max_attempts IS NOT NULL",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if let Some(override_limit) = max_override {
        if requested < override_limit {
            return Err(conflict(format!(
                "new swarm maxAttempts {requested} is below a task override {override_limit}"
            )));
        }
    }
    tx.execute(
        "UPDATE swarms SET max_attempts=?1, updated_at_ms=?2 WHERE id=?3",
        params![requested, now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    let mut events = vec![NewEvent::new(
        "swarm.attempts_changed",
        json!({
            "swarmId": swarm_id,
            "beforeMaxAttempts": before,
            "maxAttempts": requested,
            "changedBy": opt_str(object, "changedBy").unwrap_or("user"),
            "reason": opt_str(object, "reason").unwrap_or(""),
            "atMs": now_ms,
        }),
    )];
    let mut resumed = Vec::new();
    if requested > before {
        // Tasks inheriting the Swarm cap that stopped at the old cap can continue with a new
        // attempt; their historical attempts stay intact.
        let candidates: Vec<(String, i64)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT id,attempt FROM tasks WHERE swarm_id=?1 AND status='paused' \
                     AND max_attempts IS NULL AND attempt >= ?2 AND attempt < ?3 \
                     ORDER BY created_at_ms ASC, id ASC",
                )
                .map_err(internal)?;
            let rows = stmt
                .query_map(params![swarm_id, before, requested], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .map_err(internal)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(internal)?;
            rows
        };
        for (task_id, attempt) in candidates {
            tx.execute(
                "UPDATE tasks SET status='pending', assignee_member_id=NULL, lease_id=NULL, \
                 updated_at_ms=?1 WHERE id=?2",
                params![now_ms, task_id],
            )
            .map_err(tx_err)?;
            resumed.push(json!({"taskId": task_id, "previousAttempts": attempt}));
        }
        if !resumed.is_empty() && !has_non_running_ancestor(tx, swarm_id)? {
            let can_run = if matches!(state.as_str(), "running" | "created") {
                true
            } else {
                resume_auto_paused_swarm(tx, swarm_id, now_ms, &mut events)?
            };
            if can_run {
                schedule_swarm(tx, swarm_id, now_ms, &mut events)?;
            }
        }
    }
    Ok((
        json!({
            "swarmId": swarm_id,
            "beforeMaxAttempts": before,
            "maxAttempts": requested,
            "resumedTasks": resumed,
        }),
        events,
    ))
}

fn set_task_max_attempts(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let task_id = req_str(object, "taskId")?;
    let requested = object
        .get("maxAttempts")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("maxAttempts must be an integer"))?;
    let row: Option<(String, String, i64, Option<i64>)> = tx
        .query_row(
            "SELECT swarm_id,status,attempt,max_attempts FROM tasks WHERE id=?1",
            params![task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((swarm_id, status, attempt, task_override)) = row else {
        return Err(not_found("task not found"));
    };
    let (swarm_state_name, _, _, _, _, swarm_max_attempts) = swarm_state(tx, &swarm_id)?;
    if !(1..=swarm_max_attempts).contains(&requested) {
        return Err(conflict(format!(
            "task maxAttempts must be in 1..={swarm_max_attempts} (cannot exceed swarm maxAttempts)"
        )));
    }
    let before = task_override.unwrap_or(swarm_max_attempts);
    tx.execute(
        "UPDATE tasks SET max_attempts=?1, updated_at_ms=?2 WHERE id=?3",
        params![requested, now_ms, task_id],
    )
    .map_err(tx_err)?;
    let mut events = vec![NewEvent::new(
        "task.attempts_changed",
        json!({
            "swarmId": swarm_id,
            "taskId": task_id,
            "beforeMaxAttempts": before,
            "maxAttempts": requested,
            "attempt": attempt,
            "changedBy": opt_str(object, "changedBy").unwrap_or("user"),
            "reason": opt_str(object, "reason").unwrap_or(""),
            "atMs": now_ms,
        }),
    )];
    let mut resumed = false;
    if status == "paused" && attempt < requested && !has_non_running_ancestor(tx, &swarm_id)? {
        let can_run = if matches!(swarm_state_name.as_str(), "running" | "created") {
            true
        } else {
            resume_auto_paused_swarm(tx, &swarm_id, now_ms, &mut events)?
        };
        if can_run {
            tx.execute(
                "UPDATE tasks SET status='pending', assignee_member_id=NULL, lease_id=NULL, \
                 updated_at_ms=?1 WHERE id=?2",
                params![now_ms, task_id],
            )
            .map_err(tx_err)?;
            resumed = true;
            schedule_swarm(tx, &swarm_id, now_ms, &mut events)?;
        }
    }
    Ok((
        json!({
            "taskId": task_id,
            "swarmId": swarm_id,
            "beforeMaxAttempts": before,
            "maxAttempts": requested,
            "attempt": attempt,
            "resumed": resumed,
        }),
        events,
    ))
}

fn retry_task(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let task_id = req_str(object, "taskId")?;
    let row: Option<(
        String,
        String,
        i64,
        Option<i64>,
        f64,
        f64,
        Option<i64>,
    )> = tx
        .query_row(
            "SELECT swarm_id,status,attempt,max_attempts,budget_cny,spent_cny,pause_requested_at_ms \
             FROM tasks WHERE id=?1",
            params![task_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()
        .map_err(internal)?;
    let Some((
        swarm_id,
        status,
        attempt,
        task_override,
        task_budget,
        task_spent,
        task_pause_requested,
    )) = row
    else {
        return Err(not_found("task not found"));
    };
    let (
        swarm_state_name,
        swarm_budget,
        swarm_spent,
        _max_members,
        _max_concurrency,
        swarm_max_attempts,
    ) = swarm_state(tx, &swarm_id)?;
    if status != "paused" {
        return Err(conflict(format!(
            "task is {status}, not a paused retry-exhausted task"
        )));
    }
    if task_pause_requested.is_some() {
        return Err(conflict(
            "task has a pending cooperative pause request; finish or cancel it before retrying",
        ));
    }
    let effective_max = task_override.unwrap_or(swarm_max_attempts);
    if attempt < effective_max {
        return Err(conflict(format!(
            "task is not retry-exhausted (attempt {attempt} of {effective_max})"
        )));
    }
    if effective_max >= 10_000 {
        return Err(conflict("task retry limit reached"));
    }
    if !matches!(swarm_state_name.as_str(), "running" | "created" | "paused") {
        return Err(conflict(format!(
            "cannot retry a task while swarm is {swarm_state_name}"
        )));
    }
    if has_non_running_ancestor(tx, &swarm_id)? {
        return Err(conflict("an ancestor swarm is paused or terminal"));
    }
    if let Some(reason) = delegation_block_reason(tx, &swarm_id, now_ms)? {
        return Err(conflict(reason));
    }
    let active_leases: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE task_id=?1 AND status='active'",
            params![task_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if active_leases > 0 {
        return Err(conflict(
            "task still holds an active lease; retry refuses to race it",
        ));
    }
    if active_writer_on_task(tx, task_id)? {
        return Err(conflict(
            "task has a registered writer; stop and unregister it before retrying",
        ));
    }
    if swarm_budget > 0.0 && swarm_spent >= swarm_budget - 1e-9 {
        return Err(conflict(
            "swarm budget is exhausted; raise the budget before retrying",
        ));
    }
    if task_budget > 0.0 && task_spent >= task_budget - 1e-9 {
        return Err(conflict(
            "task budget is exhausted; raise the task budget before retrying",
        ));
    }
    if swarm_state_name == "paused" {
        if supervised_writers(tx, &swarm_id)? || active_writers(tx, &swarm_id)? {
            return Err(conflict(
                "cannot resume swarm until supervised workers and registered writers have stopped",
            ));
        }
        let swarm_leases: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'",
                params![swarm_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if swarm_leases > 0 {
            return Err(conflict("cannot resume swarm while active leases remain"));
        }
    }
    // A manual retry after a provider outage gets a fresh infrastructure budget too.
    clear_infra_state(tx, task_id)?;
    // Safety checks passed; mutate atomically. Historical attempts and leases stay intact.
    let new_max = effective_max + 1;
    tx.execute(
        "UPDATE tasks SET max_attempts=?1, updated_at_ms=?2 WHERE id=?3",
        params![new_max, now_ms, task_id],
    )
    .map_err(tx_err)?;
    let mut events = vec![NewEvent::new(
        "task.retry",
        json!({
            "swarmId": swarm_id,
            "taskId": task_id,
            "beforeMaxAttempts": effective_max,
            "maxAttempts": new_max,
            "attempt": attempt,
            "previousStatus": "paused",
            "changedBy": opt_str(object, "changedBy").unwrap_or("user"),
            "reason": opt_str(object, "reason").unwrap_or(""),
            "atMs": now_ms,
        }),
    )];
    let mut resumed = false;
    let mut swarm_resumed = false;
    let mut final_swarm_state = swarm_state_name.clone();
    if matches!(swarm_state_name.as_str(), "running" | "created") {
        tx.execute(
            "UPDATE tasks SET status='pending', assignee_member_id=NULL, lease_id=NULL, \
             pause_requested_at_ms=NULL, updated_at_ms=?1 WHERE id=?2",
            params![now_ms, task_id],
        )
        .map_err(tx_err)?;
        resumed = true;
        schedule_swarm(tx, &swarm_id, now_ms, &mut events)?;
    } else if swarm_paused_for_exhausted(tx, &swarm_id)?
        && resume_auto_paused_swarm(tx, &swarm_id, now_ms, &mut events)?
    {
        swarm_resumed = true;
        final_swarm_state = "running".to_string();
        tx.execute(
            "UPDATE tasks SET status='pending', assignee_member_id=NULL, lease_id=NULL, \
             pause_requested_at_ms=NULL, updated_at_ms=?1 WHERE id=?2",
            params![now_ms, task_id],
        )
        .map_err(tx_err)?;
        resumed = true;
        schedule_swarm(tx, &swarm_id, now_ms, &mut events)?;
    }
    let (final_status, final_attempt, final_lease): (String, i64, Option<String>) = tx
        .query_row(
            "SELECT status,attempt,lease_id FROM tasks WHERE id=?1",
            params![task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(internal)?;
    Ok((
        json!({
            "taskId": task_id,
            "swarmId": swarm_id,
            "beforeMaxAttempts": effective_max,
            "maxAttempts": new_max,
            "attempt": attempt,
            "currentAttempt": final_attempt,
            "status": final_status,
            "leaseId": final_lease,
            "resumed": resumed,
            "swarmState": final_swarm_state,
            "swarmResumed": swarm_resumed,
            "requiresSwarmResume": !resumed,
        }),
        events,
    ))
}

fn set_global_concurrency(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let requested = object
        .get("globalMaxConcurrency")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("globalMaxConcurrency must be an integer"))?;
    if !(0..=10_000).contains(&requested) {
        return Err(invalid("globalMaxConcurrency must be in 0..=10000"));
    }
    let before: i64 = tx
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM runtime_meta WHERE key='global_max_concurrency'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .unwrap_or(0);
    tx.execute(
        "INSERT INTO runtime_meta(key,value) VALUES('global_max_concurrency',?1) \
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![requested.to_string()],
    )
    .map_err(tx_err)?;
    let active_leases: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE status='active'",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let queued_tasks: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE status IN ('pending','ready','rework')",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let pressure = requested > 0 && active_leases >= requested;
    let changed_by = opt_str(object, "changedBy").unwrap_or("user");
    let reason = opt_str(object, "reason").unwrap_or("");
    let mut events = vec![NewEvent::new(
        "resource.concurrency_changed",
        json!({
            "scope": "runtime",
            "beforeGlobalMaxConcurrency": before,
            "globalMaxConcurrency": requested,
            "activeLeases": active_leases,
            "queuedTasks": queued_tasks,
            "pressure": pressure,
            "changedBy": changed_by,
            "reason": reason,
            "atMs": now_ms,
        }),
    )];
    if requested > 0 && active_leases > requested {
        events.push(NewEvent::new(
            "resource.pressure",
            json!({
                "scope": "runtime",
                "reason": "active_leases_exceed_new_limit",
                "globalMaxConcurrency": requested,
                "activeLeases": active_leases,
                "queuedTasks": queued_tasks,
                "policy": "existing workers are not killed; no new dispatches start until active leases drop below the new limit",
            }),
        ));
    }
    // Re-evaluate queued work immediately under the new runtime cap so raising/unlimited takes
    // effect without waiting for another unrelated event.
    let swarms_with_work: Vec<String> = {
        let mut stmt = tx
            .prepare(
                "SELECT s.id FROM swarms s \
                 WHERE s.state IN ('running','created') \
                   AND EXISTS(SELECT 1 FROM tasks t WHERE t.swarm_id=s.id AND t.status IN ('pending','ready','rework')) \
                 ORDER BY (SELECT COUNT(*) FROM task_leases l WHERE l.swarm_id=s.id AND l.status='active') ASC, \
                          s.spent_cny ASC, s.created_at_ms ASC, s.id ASC",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    for swarm_id in swarms_with_work {
        if requested > 0 {
            schedule_swarm_fair(tx, &swarm_id, now_ms, &mut events)?;
        } else {
            schedule_swarm(tx, &swarm_id, now_ms, &mut events)?;
        }
    }
    Ok((
        json!({
            "globalMaxConcurrency": requested,
            "beforeGlobalMaxConcurrency": before,
            "activeLeases": active_leases,
            "queuedTasks": queued_tasks,
            "pressure": pressure,
        }),
        events,
    ))
}

/// `resource.setQuota` — adjust the local CPU/RAM/GPU quota ceilings (039).
/// Each key is optional; omitted keys keep their current value. Lowering a
/// quota below what active leases already reserve records `resource.pressure`
/// but never kills running leases: the reservation of each lease is dynamic
/// (SUM over active leases), so capacity frees as leases end and queued work
/// is re-evaluated immediately.
fn set_local_quota(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let fields = [
        ("cpuCores", "local_cpu_quota"),
        ("memoryMb", "local_memory_mb_quota"),
        ("gpuCount", "local_gpu_quota"),
    ];
    let mut requested_values: Vec<(&str, i64)> = Vec::new();
    for (field, key) in fields {
        if let Some(value) = object.get(field) {
            let n = value
                .as_i64()
                .filter(|n| *n >= 0)
                .ok_or_else(|| invalid(format!("{field} must be a non-negative integer")))?;
            requested_values.push((key, n));
        }
    }
    if requested_values.is_empty() {
        return Err(invalid(
            "at least one of cpuCores, memoryMb, gpuCount is required",
        ));
    }
    let mut events = Vec::new();
    let mut applied: Vec<(&'static str, i64)> = Vec::new();
    for (key, requested) in requested_values {
        let before = meta_i64(tx, key)?;
        if requested == before {
            continue;
        }
        tx.execute(
            "INSERT INTO runtime_meta(key,value) VALUES(?1,?2) \
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, requested.to_string()],
        )
        .map_err(tx_err)?;
        let dim = ResourceDimension {
            meta_key: key,
            quota: requested,
            reserved: local_reserved(tx, key)?,
        };
        let pressure = dim.quota > 0 && dim.reserved > dim.quota;
        let label = match key {
            "local_cpu_quota" => "cpuCores",
            "local_memory_mb_quota" => "memoryMb",
            _ => "gpuCount",
        };
        events.push(NewEvent::new(
            "resource.quota_changed",
            json!({
                "scope": "runtime",
                "resource": label,
                "before": before,
                label: requested,
                "reserved": dim.reserved,
                "pressure": pressure,
                "changedBy": opt_str(object, "changedBy").unwrap_or("user"),
                "reason": opt_str(object, "reason").unwrap_or(""),
                "atMs": now_ms,
            }),
        ));
        if pressure {
            events.push(NewEvent::new(
                "resource.pressure",
                json!({
                    "scope": "runtime",
                    "resource": label,
                    "reason": "active_leases_exceed_new_quota",
                    "quota": requested,
                    "reserved": dim.reserved,
                    "policy": "existing leases are not killed; their demand keeps the quota overcommitted until leases end and no new dispatches start on the limiting resource",
                }),
            ));
        }
        applied.push((key, requested));
    }
    // Re-evaluate queued work under the new quotas so raising (or relaxing to
    // 0/unlimited) takes effect without waiting for another unrelated event.
    let swarms_with_work: Vec<String> = {
        let mut stmt = tx
            .prepare(
                "SELECT s.id FROM swarms s \
                 WHERE s.state IN ('running','created') \
                   AND EXISTS(SELECT 1 FROM tasks t WHERE t.swarm_id=s.id AND t.status IN ('pending','ready','rework')) \
                 ORDER BY (SELECT COUNT(*) FROM task_leases l WHERE l.swarm_id=s.id AND l.status='active') ASC, \
                          s.spent_cny ASC, s.created_at_ms ASC, s.id ASC",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    let any_limited = applied.iter().any(|(_, value)| *value > 0);
    for swarm_id in swarms_with_work {
        if any_limited {
            schedule_swarm_fair(tx, &swarm_id, now_ms, &mut events)?;
        } else {
            schedule_swarm(tx, &swarm_id, now_ms, &mut events)?;
        }
    }
    let mut result = json!({});
    let map = result.as_object_mut().unwrap();
    for (key, requested) in applied {
        let label = match key {
            "local_cpu_quota" => "cpuCores",
            "local_memory_mb_quota" => "memoryMb",
            _ => "gpuCount",
        };
        map.insert(label.to_string(), json!(requested));
    }
    Ok((result, events))
}

/// Sum of one local resource dimension reserved by active leases, via the
/// joined task's demand (dynamic count; never a denormalized counter).
fn local_reserved(tx: &Transaction<'_>, key: &str) -> Result<i64, RpcError> {
    let column = match key {
        "local_cpu_quota" => "cpu",
        "local_memory_mb_quota" => "memory_mb",
        _ => "gpu",
    };
    let sql = format!(
        "SELECT COALESCE(SUM(t.{column}),0) FROM task_leases l JOIN tasks t ON t.id=l.task_id \
         WHERE l.status='active' AND NOT EXISTS \
         (SELECT 1 FROM remote_reservations r WHERE r.lease_id=l.lease_id)"
    );
    tx.query_row(sql.as_str(), [], |r| r.get::<_, i64>(0))
        .map_err(internal)
}

/// `resource.quotas` — the live local CPU/RAM/GPU quota ledger (039).
fn resource_quotas(conn: &Connection) -> Result<Value, RpcError> {
    let dimensions = local_resource_dimensions(conn)?;
    let active_leases: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE status='active'",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let queued_tasks: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE status IN ('pending','ready','rework')",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let mut limited = false;
    let mut resources = Vec::new();
    for (_, dim) in &dimensions {
        let label = match dim.meta_key {
            "local_cpu_quota" => "cpuCores",
            "local_memory_mb_quota" => "memoryMb",
            _ => "gpuCount",
        };
        if dim.quota > 0 && dim.reserved >= dim.quota {
            limited = true;
        }
        resources.push(json!({
            "resource": label,
            "quota": dim.quota,
            "reserved": dim.reserved,
            "available": if dim.quota <= 0 { Value::Null } else { json!(dim.available()) },
            "exhausted": dim.quota > 0 && dim.reserved >= dim.quota,
        }));
    }
    Ok(json!({
        "resources": resources,
        "activeLeases": active_leases,
        "queuedTasks": queued_tasks,
        "quotaLimited": limited,
    }))
}

fn set_swarm_concurrency(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let requested = object
        .get("maxConcurrency")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("maxConcurrency must be an integer"))?;
    if !(1..=1000).contains(&requested) {
        return Err(invalid("maxConcurrency must be in 1..=1000"));
    }
    let (state, _, _, _, before, _) = swarm_state(tx, swarm_id)?;
    if matches!(state.as_str(), "completed" | "cancelled" | "failed") {
        return Err(conflict(format!(
            "cannot adjust limits for swarm in state {state}"
        )));
    }
    tx.execute(
        "UPDATE swarms SET max_concurrency=?1, updated_at_ms=?2 WHERE id=?3",
        params![requested, now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    let active_leases: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let pressure = active_leases > requested;
    let mut events = vec![NewEvent::new(
        "swarm.concurrency_changed",
        json!({
            "swarmId": swarm_id,
            "beforeMaxConcurrency": before,
            "maxConcurrency": requested,
            "activeLeases": active_leases,
            "pressure": pressure,
            "changedBy": opt_str(object, "changedBy").unwrap_or("user"),
            "reason": opt_str(object, "reason").unwrap_or(""),
            "atMs": now_ms,
        }),
    )];
    if pressure {
        events.push(NewEvent::new(
            "resource.pressure",
            json!({
                "scope": "swarm",
                "swarmId": swarm_id,
                "reason": "active_leases_exceed_new_limit",
                "maxConcurrency": requested,
                "activeLeases": active_leases,
                "policy": "running leases finish normally; new dispatches wait until capacity frees",
            }),
        ));
    }
    let global_limit: i64 = tx
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM runtime_meta WHERE key='global_max_concurrency'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .unwrap_or(0);
    if global_limit > 0 {
        schedule_swarm_fair(tx, swarm_id, now_ms, &mut events)?;
    } else {
        schedule_swarm(tx, swarm_id, now_ms, &mut events)?;
    }
    Ok((
        json!({
            "swarmId": swarm_id,
            "maxConcurrency": requested,
            "beforeMaxConcurrency": before,
            "activeLeases": active_leases,
            "pressure": pressure,
        }),
        events,
    ))
}

fn set_budget(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let budget = opt_f64(object, "budgetCny", -1.0)?;
    if object.get("budgetCny").is_none() {
        return Err(invalid("budgetCny is required"));
    }
    let (state, old_budget, spent, ..) = swarm_state(tx, swarm_id)?;
    if budget != 0.0 && budget < spent {
        return Err(conflict("new budget is below already-spent amount"));
    }
    let delegated: Option<(f64, f64)> = tx
        .query_row(
            "SELECT d.budget_cny,s.spent_cny FROM delegations d \
             JOIN swarms s ON s.id=d.child_swarm_id WHERE d.child_swarm_id=?1",
            params![swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    if let Some((allocated, _)) = delegated {
        if budget <= 0.0 || budget > allocated + 1e-9 {
            return Err(conflict(format!(
                "delegated swarm budget must be between spent and parent allocation {allocated}"
            )));
        }
    }
    let reserved: f64 = tx
        .query_row(
            "SELECT COALESCE(SUM(CASE WHEN d.budget_cny>c.spent_cny THEN d.budget_cny-c.spent_cny ELSE 0 END),0) \
             FROM delegations d JOIN swarms c ON c.id=d.child_swarm_id \
             WHERE d.parent_swarm_id=?1 AND d.status IN ('active','rework')",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if budget > 0.0 && spent + reserved > budget + 1e-9 {
        return Err(conflict(format!(
            "new budget is below spent plus active delegations ({spent} + {reserved})"
        )));
    }
    tx.execute(
        "UPDATE swarms SET budget_cny=?1, updated_at_ms=?2 WHERE id=?3",
        params![budget, now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    let mut events = vec![NewEvent::new(
        "swarm.budget_changed",
        json!({
            "swarmId": swarm_id,
            "beforeCny": old_budget,
            "afterCny": budget,
            "changedBy": opt_str(object, "changedBy").unwrap_or("user"),
            "reason": opt_str(object, "reason").unwrap_or(""),
        }),
    )];
    if matches!(state.as_str(), "running" | "created")
        && (budget > old_budget || (budget == 0.0 && old_budget > 0.0))
        && !has_non_running_ancestor(tx, swarm_id)?
    {
        schedule_swarm(tx, swarm_id, now_ms, &mut events)?;
    }
    Ok((json!({ "swarmId": swarm_id, "budgetCny": budget }), events))
}

fn set_goal(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let goal = req_str(object, "goal")?;
    let reason = opt_str(object, "reason").unwrap_or("goal updated");
    let changed_by = opt_str(object, "changedBy").unwrap_or("user");
    let row: Option<(String, String, i64, String, String, f64, f64)> = tx
        .query_row(
            "SELECT state,goal,goal_version,acceptance_json,autonomy,budget_cny,spent_cny FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()
        .map_err(internal)?;
    let Some((state, old_goal, old_version, old_acceptance_json, _autonomy, budget, spent)) = row
    else {
        return Err(not_found("swarm not found"));
    };
    if matches!(state.as_str(), "completed" | "cancelled") {
        return Err(conflict(format!(
            "cannot change goal while swarm is {state}"
        )));
    }
    let old_acceptance: Vec<Value> = serde_json::from_str(&old_acceptance_json).unwrap_or_default();
    let prior_states = list_rows(
        tx,
        "SELECT criterion_id,status,evidence_json,updated_by,updated_at_ms \
         FROM acceptance_states WHERE swarm_id=?1 ORDER BY criterion_id",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "criterionId": r.get::<_, String>(0)?,
                "status": r.get::<_, String>(1)?,
                "evidence": parse_json(&r.get::<_, String>(2)?),
                "updatedBy": r.get::<_, Option<String>>(3)?,
                "updatedAtMs": r.get::<_, i64>(4)?,
            }))
        },
    )?;
    let new_acceptance: Vec<Value> = match object.get("acceptance") {
        None | Some(Value::Null) => old_acceptance.clone(),
        Some(Value::Array(items)) => {
            let mut normalized = Vec::new();
            for (index, item) in items.iter().enumerate() {
                let criterion = item
                    .as_object()
                    .ok_or_else(|| invalid("acceptance criteria must be objects"))?;
                let text = criterion
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| invalid("acceptance criterion requires non-empty text"))?;
                let criterion_id = criterion
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("c-{}", index + 1));
                let required = criterion
                    .get("required")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let task_id = criterion
                    .get("taskId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let requires_user_confirmation = criterion_requires_user_confirmation(item);
                normalized.push(json!({
                    "id": criterion_id,
                    "text": text,
                    "required": required,
                    "taskId": task_id,
                    "requiresUserConfirmation": requires_user_confirmation,
                    "verificationMethod": criterion.get("verificationMethod").and_then(Value::as_str),
                    "evidenceSource": criterion.get("evidenceSource").and_then(Value::as_str),
                }));
            }
            normalized
        }
        Some(_) => return Err(invalid("acceptance must be an array")),
    };
    let acceptance_json = serde_json::to_string(&new_acceptance)
        .map_err(|e| invalid(format!("serialize acceptance: {e}")))?;
    let new_version = old_version + 1;
    tx.execute(
        "UPDATE swarms SET goal=?1, goal_version=?2, acceptance_json=?3, updated_at_ms=?4 WHERE id=?5",
        params![goal, new_version, acceptance_json, now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    // Do not deliver old discussion prompts or credit late completions to a new goal.
    tx.execute(
        "UPDATE messages SET status='expired' WHERE swarm_id=?1 AND sender_member_id=?2
         AND status IN ('queued','delivered') AND json_extract(payload_json,'$.threadId') IS NOT NULL",
        params![swarm_id, direct::owner(swarm_id)],
    ).map_err(tx_err)?;
    // Old acceptance evidence remains in the event log; the current version starts unverified.
    tx.execute(
        "DELETE FROM acceptance_states WHERE swarm_id=?1",
        params![swarm_id],
    )
    .map_err(tx_err)?;
    for criterion in &new_acceptance {
        if let Some(criterion_id) = criterion.get("id").and_then(Value::as_str) {
            tx.execute(
                "INSERT INTO acceptance_states(swarm_id,criterion_id,status,evidence_json,updated_at_ms) \
                 VALUES(?1,?2,'pending','{}',?3)",
                params![swarm_id, criterion_id, now_ms],
            )
            .map_err(tx_err)?;
        }
    }
    let cancel_ids = string_list(object.get("cancelTaskIds"), "cancelTaskIds")?;
    let pause_ids = string_list(object.get("pauseTaskIds"), "pauseTaskIds")?;
    let revalidate_ids = string_list(object.get("revalidateTaskIds"), "revalidateTaskIds")?;
    let mut seen = std::collections::HashSet::new();
    for id in cancel_ids
        .iter()
        .chain(pause_ids.iter())
        .chain(revalidate_ids.iter())
    {
        if !seen.insert(id.clone()) {
            return Err(invalid(format!(
                "task {id} appears in multiple impact lists"
            )));
        }
    }
    let mut events = vec![NewEvent::new(
        "swarm.goal_updated",
        json!({
            "swarmId": swarm_id,
            "oldVersion": old_version,
            "newVersion": new_version,
            "oldGoal": old_goal,
            "goal": goal,
            "reason": reason,
            "changedBy": changed_by,
            "atMs": now_ms,
            "previousAcceptance": old_acceptance,
            "acceptance": new_acceptance,
            "previousAcceptanceStates": prior_states,
            "cancelTaskIds": cancel_ids,
            "pauseTaskIds": pause_ids,
            "revalidateTaskIds": revalidate_ids,
        }),
    )];
    let mut cancelled = Vec::new();
    let mut paused = Vec::new();
    let mut revalidated = Vec::new();
    let task_exists = |id: &str| -> Result<String, RpcError> {
        let status: Option<String> = tx
            .query_row(
                "SELECT status FROM tasks WHERE id=?1 AND swarm_id=?2",
                params![id, swarm_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        status.ok_or_else(|| not_found(format!("task {id} not found in swarm")))
    };
    for task_id in &cancel_ids {
        let status = task_exists(task_id)?;
        if status == "completed" {
            return Err(conflict(format!(
                "completed task {task_id} cannot be cancelled"
            )));
        }
        if status == "cancelled" {
            continue;
        }
        let revoked: Vec<String> = {
            let mut stmt = tx
                .prepare("SELECT lease_id FROM task_leases WHERE task_id=?1 AND status='active'")
                .map_err(internal)?;
            let rows = stmt
                .query_map(params![task_id], |r| r.get::<_, String>(0))
                .map_err(internal)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(internal)?;
            rows
        };
        for lease_id in &revoked {
            tx.execute(
                "UPDATE task_leases SET status='revoked', ended_at_ms=?1 WHERE lease_id=?2",
                params![now_ms, lease_id],
            )
            .map_err(tx_err)?;
        }
        tx.execute(
            "UPDATE tasks SET status='cancelled', assignee_member_id=NULL, lease_id=NULL, updated_at_ms=?1 WHERE id=?2",
            params![now_ms, task_id],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "task.cancelled",
            json!({
                "swarmId": swarm_id,
                "taskId": task_id,
                "reason": "goal_changed",
                "previousStatus": status,
                "revokedLeases": revoked.len(),
            }),
        ));
        cancelled.push(task_id.clone());
    }
    for task_id in &pause_ids {
        let status = task_exists(task_id)?;
        if matches!(status.as_str(), "completed" | "cancelled") {
            return Err(conflict(format!(
                "task {task_id} in status {status} cannot be paused"
            )));
        }
        if status == "paused" {
            continue;
        }
        if active_writer_on_task(tx, task_id)? {
            // Cooperative per-task pause: keep the lease and fenced writer authority
            // until the worker acknowledges safe stop; do not touch sibling tasks.
            tx.execute(
                "UPDATE tasks SET status='paused', pause_requested_at_ms=?1, updated_at_ms=?1 WHERE id=?2",
                params![now_ms, task_id],
            )
            .map_err(tx_err)?;
            events.push(NewEvent::new(
                "task.cooperative_pause_requested",
                json!({
                    "swarmId": swarm_id,
                    "taskId": task_id,
                    "reason": "goal_changed",
                    "workspaceRetained": true,
                }),
            ));
            paused.push(task_id.clone());
            continue;
        }
        tx.execute(
            "UPDATE task_leases SET status='revoked', ended_at_ms=?1 WHERE task_id=?2 AND status='active'",
            params![now_ms, task_id],
        )
        .map_err(tx_err)?;
        tx.execute(
            "UPDATE tasks SET status='paused', lease_id=NULL, updated_at_ms=?1 WHERE id=?2",
            params![now_ms, task_id],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "task.paused",
            json!({
                "swarmId": swarm_id,
                "taskId": task_id,
                "reason": "goal_changed",
                "previousStatus": status,
            }),
        ));
        paused.push(task_id.clone());
    }
    for task_id in &revalidate_ids {
        let status = task_exists(task_id)?;
        if status != "completed" {
            return Err(conflict(format!(
                "task {task_id} must be completed before revalidation (is {status})"
            )));
        }
        tx.execute(
            "UPDATE tasks SET status='rework', assignee_member_id=NULL, lease_id=NULL, \
             review_passed=0, reviewed_by=NULL, updated_at_ms=?1 WHERE id=?2",
            params![now_ms, task_id],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "task.revalidation_required",
            json!({
                "swarmId": swarm_id,
                "taskId": task_id,
                "goalVersion": new_version,
                "reason": "goal changed; prior evidence retained but not valid for new version",
            }),
        ));
        revalidated.push(task_id.clone());
    }
    let added_tasks = if object.get("tasks").is_some() {
        let (planned, plan_events, _) = plan_and_insert_tasks(
            tx,
            swarm_id,
            goal,
            &new_acceptance,
            object.get("tasks"),
            PlanMode::Software,
            now_ms,
        )?;
        events.extend(plan_events);
        planned
    } else {
        Vec::new()
    };
    let required_permissions =
        string_list(object.get("requiredPermissions"), "requiredPermissions")?;
    let mut paused_for_permissions = false;
    if !required_permissions.is_empty() {
        let revocations: i64 = tx
            .execute(
                "UPDATE task_leases SET status='revoked', ended_at_ms=?1 WHERE swarm_id=?2 AND status='active'",
                params![now_ms, swarm_id],
            )
            .map_err(tx_err)? as i64;
        tx.execute(
            "UPDATE tasks SET status='paused', lease_id=NULL, updated_at_ms=?1 \
             WHERE swarm_id=?2 AND status IN ('assigned','in_progress','blocked','ready','rework')",
            params![now_ms, swarm_id],
        )
        .map_err(tx_err)?;
        tx.execute(
            "UPDATE swarm_members SET status='paused', updated_at_ms=?1 WHERE swarm_id=?2 AND status='busy'",
            params![now_ms, swarm_id],
        )
        .map_err(tx_err)?;
        tx.execute(
            "UPDATE swarms SET state='paused', updated_at_ms=?1 WHERE id=?2",
            params![now_ms, swarm_id],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "swarm.paused",
            json!({
                "swarmId": swarm_id,
                "reason": "goal_permission_approval_required",
                "requestedBy": "runtime", "source": "goal-policy", "changedBy": changed_by,
                "requiredPermissions": required_permissions,
                "revokedLeases": revocations,
            }),
        ));
        paused_for_permissions = true;
    }
    // Goal changes never delete or rewrite already-dispatched external actions;
    // retain the ledger ids so the outcome can be reconciled against the new goal.
    let retained_action_ids: Vec<String> = {
        let mut stmt = tx
            .prepare("SELECT id FROM action_ledger WHERE swarm_id=?1 ORDER BY created_at_ms, id")
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![swarm_id], |r| r.get::<_, String>(0))
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    events.push(NewEvent::new(
        "action_ledger.reconciled_goal_change",
        json!({
            "swarmId": swarm_id,
            "goalVersion": new_version,
            "retainedActionIds": retained_action_ids,
            "removedActions": 0,
        }),
    ));
    let mut paused_for_budget = false;
    if let Some(value) = object.get("estimatedCostCny") {
        let estimate = value
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or_else(|| invalid("estimatedCostCny must be a non-negative number"))?;
        if budget > 0.0 && spent + estimate > budget + 1e-9 {
            let revocations: i64 = tx
                .execute(
                    "UPDATE task_leases SET status='revoked', ended_at_ms=?1 WHERE swarm_id=?2 AND status='active'",
                    params![now_ms, swarm_id],
                )
                .map_err(tx_err)? as i64;
            tx.execute(
                "UPDATE tasks SET status='paused', lease_id=NULL, updated_at_ms=?1 \
                 WHERE swarm_id=?2 AND status IN ('assigned','in_progress','blocked','ready','rework')",
                params![now_ms, swarm_id],
            )
            .map_err(tx_err)?;
            tx.execute(
                "UPDATE swarm_members SET status='paused', updated_at_ms=?1 WHERE swarm_id=?2 AND status='busy'",
                params![now_ms, swarm_id],
            )
            .map_err(tx_err)?;
            tx.execute(
                "UPDATE swarms SET state='paused', updated_at_ms=?1 WHERE id=?2",
                params![now_ms, swarm_id],
            )
            .map_err(tx_err)?;
            events.push(NewEvent::new(
                "swarm.paused",
                json!({
                    "swarmId": swarm_id,
                    "reason": "goal_budget_approval_required",
                    "requestedBy": "runtime", "source": "goal-policy", "changedBy": changed_by,
                    "estimatedCostCny": estimate,
                    "spentCny": spent,
                    "budgetCny": budget,
                    "revokedLeases": revocations,
                }),
            ));
            paused_for_budget = true;
        }
    }
    if paused_for_budget || paused_for_permissions {
        // Approval pause already moved affected tasks to paused; leave them paused.
    } else {
        schedule_swarm(tx, swarm_id, now_ms, &mut events)?;
    }
    let final_state: String = tx
        .query_row(
            "SELECT state FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    Ok((
        json!({
            "swarmId": swarm_id,
            "state": final_state,
            "goal": goal,
            "goalVersion": new_version,
            "acceptance": new_acceptance,
            "pausedForBudget": paused_for_budget,
            "pausedForPermissions": paused_for_permissions,
            "requiredPermissions": required_permissions,
            "actionLedger": {
                "retainedActionIds": retained_action_ids,
                "removedActions": 0,
            },
            "impact": {
                "cancelledTasks": cancelled,
                "pausedTasks": paused,
                "revalidationTasks": revalidated,
                "addedTasks": added_tasks,
                "previousAcceptanceStates": prior_states,
            },
        }),
        events,
    ))
}

fn resource_status(conn: &Connection, _params: &Value) -> Result<Value, RpcError> {
    let global_limit: i64 = conn
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM runtime_meta WHERE key='global_max_concurrency'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .unwrap_or(0);
    let local = local_resource_dimensions(conn)?;
    let local_quota_limited = local
        .iter()
        .any(|(_, dim)| dim.quota > 0 && dim.reserved >= dim.quota);
    let active_leases: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE status='active'",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let queued_tasks: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE status IN ('pending','ready','rework')",
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let swarms = list_rows(
        conn,
        "SELECT s.id,s.state,s.max_concurrency,s.spent_cny,s.budget_cny,\
         (SELECT COUNT(*) FROM task_leases l WHERE l.swarm_id=s.id AND l.status='active'),\
         (SELECT COUNT(*) FROM tasks t WHERE t.swarm_id=s.id AND t.status IN ('pending','ready','rework')) \
         FROM swarms s WHERE s.state IN ('running','created','paused') ORDER BY s.created_at_ms ASC, s.id ASC",
        &[],
        |r| {
            Ok(json!({
                "swarmId": r.get::<_, String>(0)?,
                "state": r.get::<_, String>(1)?,
                "maxConcurrency": r.get::<_, i64>(2)?,
                "spentCny": r.get::<_, f64>(3)?,
                "budgetCny": r.get::<_, f64>(4)?,
                "activeLeases": r.get::<_, i64>(5)?,
                "waitingTasks": r.get::<_, i64>(6)?,
            }))
        },
    )?;
    Ok(json!({
        "globalMaxConcurrency": global_limit,
        "activeLeases": active_leases,
        "queuedTasks": queued_tasks,
        "globalCapacityReached": global_limit > 0 && active_leases >= global_limit,
        "localResources": json!({
            "cpuCores": { "quota": local[0].1.quota, "reserved": local[0].1.reserved, "available": if local[0].1.quota <= 0 { Value::Null } else { json!(local[0].1.available()) } },
            "memoryMb": { "quota": local[1].1.quota, "reserved": local[1].1.reserved, "available": if local[1].1.quota <= 0 { Value::Null } else { json!(local[1].1.available()) } },
            "gpuCount": { "quota": local[2].1.quota, "reserved": local[2].1.reserved, "available": if local[2].1.quota <= 0 { Value::Null } else { json!(local[2].1.available()) } },
            "quotaLimited": local_quota_limited,
        }),
        "swarms": swarms,
    }))
}

fn cost_attribution(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let (budget, ledger_spent): (f64, f64) = conn.query_row(
        "SELECT budget_cny,spent_cny FROM swarms WHERE id=?1", params![swarm_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional().map_err(internal)?
      .ok_or_else(|| not_found("swarm not found"))?;
    let member_names: HashMap<String, (String,String)> = {
        let mut stmt = conn.prepare("SELECT id,name,role FROM swarm_members WHERE swarm_id=?1").map_err(internal)?;
        let mapped = stmt.query_map(params![swarm_id], |r| Ok((r.get::<_,String>(0)?,(r.get::<_,String>(1)?,r.get::<_,String>(2)?))))
            .map_err(internal)?.collect::<Result<Vec<_>,_>>().map_err(internal)?;
        mapped.into_iter().collect()
    };
    let mut by_member: HashMap<String, (f64,i64)> = HashMap::new();
    let mut by_model: HashMap<String, (f64,i64)> = HashMap::new();
    let mut by_task: HashMap<String, (f64,i64)> = HashMap::new();
    let mut total = 0.0;
    let mut stmt = conn.prepare(
        "SELECT COALESCE(json_extract(payload_json,'$.taskId'),''), \
                COALESCE(json_extract(payload_json,'$.memberId'),''), \
                COALESCE(json_extract(payload_json,'$.model'), CASE WHEN json_extract(payload_json,'$.kind')='model' THEN 'unreported-model' ELSE COALESCE(json_extract(payload_json,'$.kind'),'unknown') END), \
                SUM(CAST(json_extract(payload_json,'$.amountCny') AS REAL)), COUNT(*) \
         FROM events WHERE kind='cost.recorded' AND swarm_id=?1 GROUP BY 1,2,3",
    ).map_err(internal)?;
    let aggregated = stmt.query_map(params![swarm_id], |r| Ok((
        r.get::<_,String>(0)?, r.get::<_,String>(1)?, r.get::<_,String>(2)?,
        r.get::<_,f64>(3)?, r.get::<_,i64>(4)?,
    ))).map_err(internal)?.collect::<Result<Vec<_>,_>>().map_err(internal)?;
    for (task, member, model, amount, count) in aggregated {
        total += amount;
        let em = by_member.entry(member).or_insert((0.0,0)); em.0 += amount; em.1 += count;
        let eo = by_model.entry(model).or_insert((0.0,0)); eo.0 += amount; eo.1 += count;
        if !task.is_empty() { let et = by_task.entry(task).or_insert((0.0,0)); et.0 += amount; et.1 += count; }
    }
    let member_rows: Vec<Value> = by_member.into_iter().map(|(id,(amount,count))| {
        let (name,role)=member_names.get(&id).cloned().unwrap_or(("".into(),"".into()));
        json!({"memberId":id,"name":name,"role":role,"amountCny":amount,"charges":count})
    }).collect();
    let model_rows: Vec<Value> = by_model.into_iter().map(|(model,(amount,count))| json!({
        "model":model,"amountCny":amount,"charges":count
    })).collect();
    let task_rows: Vec<Value> = by_task.into_iter().map(|(id,(amount,count))| json!({
        "taskId":id,"amountCny":amount,"charges":count
    })).collect();
    let trend: Vec<Value> = {
        let mut stmt = conn.prepare(
            "SELECT CAST(occurred_at_ms/3600000 AS INTEGER)*3600000 AS bucket, \
                    SUM(CAST(json_extract(payload_json,'$.amountCny') AS REAL)), COUNT(*) \
             FROM events WHERE kind='cost.recorded' AND swarm_id=?1 \
             GROUP BY bucket ORDER BY bucket DESC LIMIT 48",
        ).map_err(internal)?;
        let mut v = stmt.query_map(params![swarm_id], |r| Ok(json!({
            "bucketStartMs":r.get::<_,i64>(0)?,"amountCny":r.get::<_,f64>(1)?,"charges":r.get::<_,i64>(2)?
        }))).map_err(internal)?.collect::<Result<Vec<_>,_>>().map_err(internal)?;
        v.reverse(); v
    };
    let alerts: Vec<Value> = {
        let mut stmt = conn.prepare(
            "SELECT occurred_at_ms,payload_json FROM events WHERE kind='cost.alert' AND swarm_id=?1 \
             ORDER BY seq DESC LIMIT 10",
        ).map_err(internal)?;
        let v = stmt.query_map(params![swarm_id], |r| {
            let at: i64 = r.get(0)?;
            let raw: String = r.get(1)?;
            Ok(json!({"atMs":at,"payload":serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null)}))
        }).map_err(internal)?.collect::<Result<Vec<_>,_>>().map_err(internal)?;
        v
    };
    Ok(json!({
        "swarmId":swarm_id,"budgetCny":budget,"budgetUnlimited":budget<=0.0,
        "ledgerSpentCny":ledger_spent,"attributedSpentCny":total,
        "attributionNote":"sums recorded cost.recorded events; ledger may include legacy/direct adjustments not present in event history",
        "byTask":task_rows,"byMember":member_rows,"byModel":model_rows,
        "hourlyTrend":trend,"costAlerts":alerts,
    }))
}

fn resource_cleanup_check(conn: &Connection, root: &crate::paths::SwarmRoot, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    conn.query_row("SELECT 1 FROM swarms WHERE id=?1", params![swarm_id], |_| Ok(()))
        .optional().map_err(internal)?.ok_or_else(|| not_found("swarm not found"))?;
    let active_leases: i64 = conn.query_row(
        "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'", params![swarm_id], |r| r.get(0),
    ).map_err(internal)?;
    let active_writers: i64 = conn.query_row(
        "SELECT COUNT(*) FROM task_writers WHERE swarm_id=?1 AND ended_at_ms IS NULL", params![swarm_id], |r| r.get(0),
    ).map_err(internal)?;
    let active_processes: i64 = conn.query_row(
        "SELECT COUNT(*) FROM supervised_processes p JOIN swarm_members m ON m.id=p.owner_id \
         WHERE m.swarm_id=?1 AND p.owner_kind='swarm_member' AND p.state IN ('starting','running')",
        params![swarm_id], |r| r.get(0),
    ).map_err(internal)?;
    let tasks = {
        let mut stmt = conn.prepare(
            "SELECT id,title,status,worktree_path FROM tasks WHERE swarm_id=?1 ORDER BY created_at_ms",
        ).map_err(internal)?;
        let mapped = stmt.query_map(params![swarm_id], |r| Ok((
            r.get::<_,String>(0)?, r.get::<_,String>(1)?, r.get::<_,String>(2)?, r.get::<_,Option<String>>(3)?,
        ))).map_err(internal)?.collect::<Result<Vec<_>,_>>().map_err(internal)?;
        mapped
    };
    let mut protected = Vec::new();
    let mut reclaimable = Vec::new();
    for (id,title,status,path) in tasks {
        let writer: i64 = conn.query_row(
            "SELECT COUNT(*) FROM task_writers WHERE task_id=?1 AND ended_at_ms IS NULL", params![id], |r| r.get(0),
        ).map_err(internal)?;
        let Some(path) = path else { continue };
        if writer > 0 || !matches!(status.as_str(), "completed" | "cancelled") {
            protected.push(json!({"taskId":id,"title":title,"status":status,"reason":if writer>0 {"active_writer"} else {"unfinished_task"},"worktree":path}));
            continue;
        }
        let worktree = if std::path::Path::new(&path).is_absolute() { std::path::PathBuf::from(&path) } else { root.path().join(&path) };
        let dirty = match std::process::Command::new("git").arg("-C").arg(&worktree).args(["status","--porcelain"]).output() {
            Ok(out) if out.status.success() => !String::from_utf8_lossy(&out.stdout).trim().is_empty(),
            _ => true,
        };
        if dirty {
            protected.push(json!({"taskId":id,"title":title,"status":status,"reason":"uncommitted_changes_or_missing_worktree","worktree":path}));
        } else {
            reclaimable.push(json!({"taskId":id,"title":title,"worktree":path}));
        }
    }
    let log_bytes = fn_dir_size(&root.path().join("logs"));
    let protected_ok = active_leases == 0 && active_writers == 0 && active_processes == 0 && protected.iter().all(|p| p["reason"] == "unfinished_task");
    Ok(json!({
        "swarmId":swarm_id,"checkedAtMs":crate::util::now_ms(),
        "activeLeases":active_leases,"activeWriters":active_writers,"activeProcesses":active_processes,
        "safeToReclaimCleanWorktrees":protected_ok,"reclaimableWorktrees":reclaimable,
        "protectedWorktrees":protected,"logBytes":log_bytes,
        "actions": if active_writers>0 {json!(["stop or safely end active writers before cleanup"])} else if active_leases>0 {json!(["wait for active leases to finish before cleanup"])} else {json!([])}
    }))
}

fn fn_dir_size(dir: &std::path::Path) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() { total += fn_dir_size(&entry.path()); } else { total += meta.len(); }
    }
    total
}

fn archive_error(error: String, default_code: ErrorCode) -> RpcError {
    let lower = error.to_lowercase();
    if lower.contains("not found") || lower.contains("no such file") {
        not_found(error)
    } else if lower.contains("must be")
        || lower.contains("active lease")
        || lower.contains("already")
    {
        conflict(error)
    } else {
        RpcError::new(default_code, error)
    }
}

fn profile_error(error: String) -> RpcError {
    let lower = error.to_lowercase();
    if lower.contains("not found") || lower.contains("no such file") {
        not_found(error)
    } else if lower.contains("must be")
        || lower.contains("stale")
        || lower.contains("pinned")
        || lower.contains("no pending")
        || lower.contains("not found")
    {
        conflict(error)
    } else {
        RpcError::new(ErrorCode::Internal, error)
    }
}

fn profile_write(
    root: &crate::paths::SwarmRoot,
    params: &Value,
    now_ms: i64,
    op: fn(&crate::paths::SwarmRoot, &Value, i64) -> Result<(Value, Vec<(String, Value)>), String>,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let (value, events) = op(root, params, now_ms).map_err(profile_error)?;
    Ok((
        value,
        events
            .into_iter()
            .map(|(kind, payload)| NewEvent::new(kind, payload))
            .collect(),
    ))
}

fn prune_archive(
    tx: &Transaction<'_>,
    root: &crate::paths::SwarmRoot,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let archive_id = opt_str(object, "archiveId");
    let older_than_days = match object.get("olderThanDays") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(|| invalid("olderThanDays must be a positive integer"))?,
        ),
    };
    if archive_id.is_none() && older_than_days.is_none() {
        return Err(invalid("archive.prune requires archiveId or olderThanDays"));
    }
    let cutoff = older_than_days.map(|days| now_ms - days * 86_400_000);
    let archives = crate::archive::list_archives(root)
        .map_err(|e| RpcError::new(ErrorCode::Internal, format!("archive list: {e}")))?;
    if let Some(requested) = archive_id {
        if !archives
            .iter()
            .any(|a| a["archiveId"].as_str() == Some(requested))
        {
            return Err(not_found(format!("archive {requested} not found")));
        }
    }
    let mut pruned = Vec::new();
    let mut events = Vec::new();
    for summary in archives {
        let Some(id) = summary["archiveId"].as_str().map(str::to_string) else {
            continue;
        };
        if let Some(requested) = archive_id {
            if id != requested {
                continue;
            }
        }
        if let Some(cutoff) = cutoff {
            let archived_at = summary["archivedAtMs"].as_i64().unwrap_or(0);
            if archived_at >= cutoff {
                continue;
            }
        }
        let swarm_id = summary["sourceSwarmId"]
            .as_str()
            .unwrap_or(id.as_str())
            .to_string();
        let state: Option<String> = tx
            .query_row(
                "SELECT state FROM swarms WHERE id=?1",
                params![swarm_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        if let Some(state) = state {
            if !matches!(state.as_str(), "completed" | "cancelled") {
                return Err(conflict(format!(
                    "cannot prune archive {id}: swarm is still {state}"
                )));
            }
            let active: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'",
                    params![swarm_id],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if active > 0 {
                return Err(conflict(format!(
                    "cannot prune archive {id}: swarm has active leases"
                )));
            }
        }
        let archive_doc = crate::archive::read_archive(root, &id)
            .map_err(|e| archive_error(e, ErrorCode::NotFound))?;
        if archive_doc["integrity"]["degraded"].as_bool() == Some(true) {
            return Err(conflict(
                "cannot prune archive while referenced objects are missing/degraded",
            ));
        }
        let released_refs = tx
            .execute(
                "DELETE FROM object_refs WHERE owner_kind='archive' AND owner_id=?1",
                params![swarm_id],
            )
            .map_err(tx_err)?;
        crate::archive::remove_archive(root, &id)
            .map_err(|e| archive_error(e, ErrorCode::Internal))?;
        events.push(NewEvent::new(
            "archive.pruned",
            json!({
                "archiveId": id,
                "swarmId": swarm_id,
                "releasedObjectRefs": released_refs,
                "reason": if archive_id.is_some() { "requested" } else { "retention" },
            }),
        ));
        pruned.push(id);
    }
    Ok((json!({ "pruned": pruned, "count": pruned.len() }), events))
}

fn import_template_cmd(
    params: &Value,
    root: &crate::paths::SwarmRoot,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let template_value = object
        .get("template")
        .cloned()
        .unwrap_or_else(|| params.clone());
    let template = crate::templates::import_template(root, &template_value)
        .map_err(|e| RpcError::invalid_request(e))?;
    let _ = now_ms;
    Ok((
        json!({
            "template": crate::templates::template_json(&template),
            "imported": true,
        }),
        vec![NewEvent::new(
            "template.imported",
            json!({"templateId": template.id, "version": template.version}),
        )],
    ))
}

fn restore_archive_cmd(
    tx: &Transaction<'_>,
    root: &crate::paths::SwarmRoot,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let archive_id = req_str(object, "archiveId")?;
    let archive = crate::archive::read_archive(root, archive_id)
        .map_err(|e| archive_error(e, ErrorCode::NotFound))?;
    if archive["integrity"]["degraded"].as_bool() == Some(true) {
        return Err(conflict(
            "archive integrity is degraded; restore is refused until objects are recovered",
        ));
    }
    let archived_swarm = &archive["swarm"];
    let mut create = json!({
        "goal": archived_swarm["goal"],
        "autonomy": archived_swarm["autonomy"].as_str().unwrap_or("guarded"),
        "budgetCny": opt_f64(object, "budgetCny", 100.0)?,
        "acceptance": archived_swarm["acceptance"].clone(),
        "autoTeam": false,
    });
    if let Some(project) = archived_swarm.get("projectRoot").and_then(Value::as_str) {
        create["projectRoot"] = json!(project);
    }
    let (created, mut events) = create_swarm(tx, root, &create, now_ms)?;
    let new_swarm_id = created["swarmId"].as_str().unwrap_or_default().to_string();
    let mut restored_members = Vec::new();
    for member in archive["members"].as_array().cloned().unwrap_or_default() {
        let params = json!({
            "swarmId": new_swarm_id,
            "role": member["role"],
            "name": member["name"],
            "capabilities": member["capabilities"],
            "model": member["model"],
        });
        match add_member(tx, &params, now_ms) {
            Ok((added, member_events)) => {
                events.extend(member_events);
                restored_members.push(added["memberId"].clone());
            }
            Err(_) => {}
        }
    }
    events.push(NewEvent::new(
        "archive.restored",
        json!({
            "archiveId": archive_id,
            "swarmId": new_swarm_id,
            "restoredMembers": restored_members,
            "note": "restored as a new Swarm; permissions/budgets require fresh authorization",
        }),
    ));
    Ok((
        json!({
            "archiveId": archive_id,
            "swarmId": new_swarm_id,
            "state": created["state"],
            "restoredMembers": restored_members,
            "freshAuthorizationRequired": true,
        }),
        events,
    ))
}

fn promote_team_cmd(
    tx: &Transaction<'_>,
    root: &crate::paths::SwarmRoot,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let name = opt_str(object, "name");
    let team = crate::archive::promote_team(tx, root, swarm_id, name, now_ms)
        .map_err(|e| archive_error(e, ErrorCode::Internal))?;
    let team_id = team["teamId"].as_str().unwrap_or("").to_string();
    let mut registered_refs = 0usize;
    for deliverable in team["experience"]["deliverables"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        if let Some(digest) = deliverable["digest"].as_str() {
            if crate::objects::is_valid_digest(digest) {
                let inserted = tx
                    .execute(
                        "INSERT OR REPLACE INTO object_refs(owner_kind,owner_id,role,digest,created_at_ms) \
                         SELECT 'team',?1,'experience',?2,?3 \
                         WHERE EXISTS(SELECT 1 FROM objects WHERE digest=?2)",
                        params![team_id, digest, now_ms],
                    )
                    .map_err(tx_err)?;
                registered_refs += inserted;
            }
        }
    }
    let event = NewEvent::new(
        "team.promoted",
        json!({
            "teamId": team_id,
            "swarmId": swarm_id,
            "name": team["name"],
            "roleCount": team["roles"].as_array().map(|a| a.len()).unwrap_or(0),
            "registeredObjectRefs": registered_refs,
        }),
    );
    Ok((json!({ "teamId": team_id, "team": team }), vec![event]))
}

fn apply_team_cmd(
    tx: &Transaction<'_>,
    root: &crate::paths::SwarmRoot,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let team_id = req_str(object, "teamId")?;
    let team = crate::archive::read_team(root, team_id)
        .map_err(|e| archive_error(e, ErrorCode::Internal))?;
    let (state, ..) = swarm_state(tx, swarm_id)?;
    if !matches!(state.as_str(), "running" | "created") {
        return Err(conflict(format!("swarm is {state}")));
    }
    let target_project: Option<String> = tx
        .query_row(
            "SELECT project_root FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if let Some(scope) = team.get("projectScopeHash").and_then(Value::as_str) {
        if crate::archive::project_scope_hash(target_project.as_deref()).as_deref() != Some(scope) {
            return Err(conflict(
                "team profile belongs to a different project scope; project-isolated experience cannot cross projects",
            ));
        }
    }
    let (profile_version, profile_config) =
        crate::profiles::effective_profile(&team).map_err(profile_error)?;
    let existing_link: (Option<String>, Option<i64>) = tx
        .query_row(
            "SELECT team_id,team_profile_version FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(internal)?;
    if let Some(linked_team) = &existing_link.0 {
        if linked_team != team_id {
            return Err(conflict(
                "swarm is already linked to another long-term team",
            ));
        }
        if let Some(linked_version) = existing_link.1 {
            if linked_version != profile_version {
                return Err(conflict(format!(
                    "swarm is already linked to profile version {linked_version}; new profile versions apply to future runs only"
                )));
            }
        }
    }
    if existing_link.0.is_none() {
        tx.execute(
            "UPDATE swarms SET team_id=?1,team_profile_version=?2,updated_at_ms=?3 WHERE id=?4",
            params![team_id, profile_version, now_ms, swarm_id],
        )
        .map_err(tx_err)?;
    }
    let (_, _, _, max_members, _, _) = swarm_state(tx, swarm_id)?;
    let roles: Vec<Value> = profile_config
        .get("roles")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| team["roles"].as_array().cloned())
        .ok_or_else(|| invalid("team roles are invalid"))?;
    let existing: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare("SELECT role,name FROM swarm_members WHERE swarm_id=?1")
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![swarm_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    let mut count = existing.len() as i64;
    let mut added = Vec::new();
    let mut skipped = Vec::new();
    let mut events = Vec::new();
    for role in &roles {
        let role_name = role["role"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("team role requires role name"))?;
        let name = role["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(role_name);
        if existing.iter().any(|(r, n)| r == role_name && n == name) {
            skipped.push(json!({ "role": role_name, "name": name }));
            continue;
        }
        if count >= max_members {
            return Err(conflict("swarm member limit reached"));
        }
        let capabilities = role
            .get("capabilities")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let model = role.get("model").and_then(Value::as_str);
        let requested_caps = string_list(Some(&capabilities), "capabilities")?;
        validate_child_grants(tx, swarm_id, &requested_caps, &[], &[])?;
        let member_id = format!("m-{}", uuid_v4());
        // Reused teams never carry directory/tool grants or budgets from the old Swarm.
        tx.execute(
            "INSERT INTO swarm_members(id,swarm_id,role,kind,name,capabilities_json,allowed_dirs_json,\
             allowed_tools_json,model,status,budget_cny,spent_cny,created_at_ms,updated_at_ms) \
             VALUES(?1,?2,?3,'ephemeral',?4,?5,'[]','[]',?6,'idle',0,0,?7,?7)",
            params![
                member_id,
                swarm_id,
                role_name,
                name,
                capabilities.to_string(),
                model,
                now_ms
            ],
        )
        .map_err(tx_err)?;
        count += 1;
        events.push(NewEvent::new(
            "member.added",
            json!({
                "swarmId": swarm_id,
                "memberId": member_id,
                "role": role_name,
                "name": name,
                "kind": "ephemeral",
                "capabilities": capabilities,
                "model": model,
                "fromTeam": team_id,
                "teamProfileVersion": profile_version,
            }),
        ));
        added.push(json!({
            "memberId": member_id,
            "role": role_name,
            "name": name,
            "capabilities": capabilities,
            "model": model,
        }));
    }
    schedule_swarm(tx, swarm_id, now_ms, &mut events)?;
    events.push(NewEvent::new(
        "team.applied",
        json!({
            "swarmId": swarm_id,
            "teamId": team_id,
            "teamProfileVersion": profile_version,
            "name": team["name"],
            "addedMembers": added,
            "skippedRoles": skipped,
        }),
    ));
    Ok((
        json!({
            "swarmId": swarm_id,
            "teamId": team_id,
            "teamProfileVersion": profile_version,
            "addedMembers": added,
            "skippedRoles": skipped,
            "freshAuthorizationRequired": true,
        }),
        events,
    ))
}

fn delete_team_cmd(
    tx: &Transaction<'_>,
    root: &crate::paths::SwarmRoot,
    params: &Value,
    _now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let team_id = req_str(object, "teamId")?;
    crate::archive::delete_team(root, team_id)
        .map_err(|e| archive_error(e, ErrorCode::Internal))?;
    let released_refs = tx
        .execute(
            "DELETE FROM object_refs WHERE owner_kind='team' AND owner_id=?1",
            params![team_id],
        )
        .map_err(tx_err)?;
    Ok((
        json!({ "teamId": team_id, "deleted": true, "releasedObjectRefs": released_refs }),
        vec![NewEvent::new(
            "team.deleted",
            json!({ "teamId": team_id, "releasedObjectRefs": released_refs }),
        )],
    ))
}

fn goal_history(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let current: Option<(String, i64, String)> = conn
        .query_row(
            "SELECT goal,goal_version,acceptance_json FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((current_goal, current_version, current_acceptance_json)) = current else {
        return Err(not_found("swarm not found"));
    };
    let pattern = format!("%{swarm_id}%");
    let rows = list_rows(
        conn,
        "SELECT seq,occurred_at_ms,kind,payload_json FROM events \
         WHERE payload_json LIKE ?1 AND kind IN ('swarm.created','swarm.goal_updated') \
         ORDER BY seq ASC",
        &[&pattern],
        |r| {
            Ok(json!({
                "seq": r.get::<_, i64>(0)?,
                "atMs": r.get::<_, i64>(1)?,
                "kind": r.get::<_, String>(2)?,
                "payload": parse_json(&r.get::<_, String>(3)?),
            }))
        },
    )?;
    let mut goals = Vec::new();
    for row in rows {
        let kind = row["kind"].as_str().unwrap_or("");
        let payload = &row["payload"];
        if payload["swarmId"].as_str() != Some(swarm_id) {
            continue;
        }
        if kind == "swarm.created" {
            goals.push(json!({
                "version": 1,
                "goal": payload["goal"],
                "acceptance": payload.get("acceptance").cloned().unwrap_or(Value::Null),
                "atMs": row["atMs"],
                "seq": row["seq"],
                "changedBy": "create",
                "reason": "initial goal",
            }));
        } else if kind == "swarm.goal_updated" {
            goals.push(json!({
                "version": payload["newVersion"],
                "previousVersion": payload["oldVersion"],
                "previousGoal": payload["oldGoal"],
                "goal": payload["goal"],
                "acceptance": payload.get("acceptance").cloned().unwrap_or(Value::Null),
                "atMs": payload.get("atMs").cloned().unwrap_or(row["atMs"].clone()),
                "seq": row["seq"],
                "changedBy": payload["changedBy"],
                "reason": payload["reason"],
                "previousAcceptanceStates": payload.get("previousAcceptanceStates").cloned().unwrap_or(json!([])),
            }));
        }
    }
    if !goals
        .iter()
        .any(|entry| entry["version"].as_i64() == Some(current_version))
    {
        goals.push(json!({
            "version": current_version,
            "goal": current_goal,
            "acceptance": parse_json(&current_acceptance_json),
            "changedBy": "unknown",
            "reason": "reconstructed from current state",
        }));
    }
    Ok(json!({
        "swarmId": swarm_id,
        "currentVersion": current_version,
        "currentGoal": current_goal,
        "goals": goals,
    }))
}

/// Task-linked acceptance evidence is version-sensitive: a new deliverable or rework invalidates
/// previously satisfied/failed criteria so old results cannot certify the new artifact version.
pub(crate) fn invalidate_task_acceptance(
    tx: &Transaction<'_>,
    swarm_id: &str,
    task_id: &str,
    reason: &str,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<(), RpcError> {
    let acceptance_json: String = tx
        .query_row(
            "SELECT acceptance_json FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .unwrap_or_else(|| "[]".to_string());
    let criteria: Vec<Value> = serde_json::from_str(&acceptance_json).unwrap_or_default();
    for criterion in criteria {
        if criterion.get("taskId").and_then(Value::as_str) != Some(task_id) {
            continue;
        }
        let Some(criterion_id) = criterion.get("id").and_then(Value::as_str) else {
            continue;
        };
        let prior: Option<(String, String)> = tx
            .query_row(
                "SELECT status,evidence_json FROM acceptance_states \
                 WHERE swarm_id=?1 AND criterion_id=?2",
                params![swarm_id, criterion_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(internal)?;
        let Some((previous_status, previous_evidence)) = prior else {
            continue;
        };
        if previous_status == "pending" {
            continue;
        }
        tx.execute(
            "UPDATE acceptance_states SET status='pending', evidence_json='{}', \
             updated_by='runtime', updated_at_ms=?1 WHERE swarm_id=?2 AND criterion_id=?3",
            params![now_ms, swarm_id, criterion_id],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "acceptance.invalidated",
            json!({
                "swarmId": swarm_id,
                "taskId": task_id,
                "criterionId": criterion_id,
                "previousStatus": previous_status,
                "previousEvidence": parse_json(&previous_evidence),
                "reason": reason,
                "invalidatedAtMs": now_ms,
                "note": "prior evidence is kept in this event but no longer certifies the current deliverable version",
            }),
        ));
    }
    Ok(())
}

fn latest_task_deliverable(
    tx: &Transaction<'_>,
    task_id: &str,
) -> Result<Option<(String, Option<String>, Option<String>)>, RpcError> {
    tx.query_row(
        "SELECT id,digest,ref_uri FROM deliverables WHERE task_id=?1 \
         ORDER BY created_at_ms DESC, rowid DESC LIMIT 1",
        params![task_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .map_err(internal)
}

fn latest_swarm_deliverables(
    tx: &Transaction<'_>,
    swarm_id: &str,
) -> Result<Vec<(String, Option<String>, Option<String>)>, RpcError> {
    let mut stmt = tx
        .prepare(
            "SELECT d.id,d.digest,d.ref_uri FROM deliverables d \
             WHERE d.swarm_id=?1 AND d.rowid = ( \
               SELECT d2.rowid FROM deliverables d2 WHERE d2.task_id=d.task_id \
               ORDER BY d2.created_at_ms DESC, d2.rowid DESC LIMIT 1)",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![swarm_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(internal)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(internal)?);
    }
    Ok(out)
}

fn member_has_reviewer_authority(role: &str, capabilities_json: &str) -> bool {
    let role_lower = role.to_lowercase();
    if matches!(role_lower.as_str(), "implementer" | "worker") {
        return false;
    }
    if matches!(
        role_lower.as_str(),
        "reviewer" | "evaluator" | "qa" | "auditor"
    ) {
        return true;
    }
    let capabilities: Vec<String> = serde_json::from_str(capabilities_json).unwrap_or_default();
    capabilities.iter().any(|capability| {
        let lower = capability.to_lowercase();
        matches!(
            lower.as_str(),
            "review" | "reviewer" | "evaluate" | "evaluator" | "acceptance" | "qa" | "audit"
        )
    })
}

fn ref_uri_matches(actual: Option<&str>, wanted: &str) -> bool {
    let Some(actual) = actual else {
        return false;
    };
    actual == wanted
        || actual
            .strip_prefix("git:")
            .map(|sha| sha == wanted)
            .unwrap_or(false)
}

fn validate_integration_branch_binding(
    tx: &Transaction<'_>,
    swarm_id: &str,
    integration_branch: Option<&str>,
    linked_task: Option<&str>,
    branch: &str,
) -> Result<(), RpcError> {
    let Some(swarm_branch) = integration_branch else {
        return Err(conflict("swarm has no integration branch"));
    };
    if branch != swarm_branch {
        return Err(conflict(
            "evidence references a stale or different integration branch",
        ));
    }
    if let Some(task_id) = linked_task {
        let row: Option<(Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT branch,(SELECT status FROM integration_queue q WHERE q.task_id=tasks.id \
                 ORDER BY q.id DESC LIMIT 1) FROM tasks WHERE id=?1 AND swarm_id=?2",
                params![task_id, swarm_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(internal)?;
        let Some((task_branch, latest_status)) = row else {
            return Err(not_found("task not found"));
        };
        let has_branch = task_branch
            .as_deref()
            .map(|b| !b.trim().is_empty())
            .unwrap_or(false);
        if !has_branch || latest_status.as_deref() != Some("merged") {
            return Err(conflict(
                "task deliverable is not merged into the current integration artifact",
            ));
        }
    } else {
        let unintegrated: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM tasks t WHERE t.swarm_id=?1 AND t.status='completed' \
                 AND t.branch IS NOT NULL AND ( \
                   SELECT q.status FROM integration_queue q WHERE q.task_id=t.id \
                   ORDER BY q.id DESC LIMIT 1) IS NOT 'merged'",
                params![swarm_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if unintegrated > 0 {
            return Err(conflict(
                "integration branch still has unmerged completed artifact changes",
            ));
        }
    }
    Ok(())
}

/// Binds acceptance evidence to the current artifact version. A task-linked criterion must cite
/// that task's latest deliverable (or its merged integration branch); a global criterion must cite
/// a task's latest deliverable or the current integration branch with no unmerged completed work.
/// Explicit stale references are rejected even for trusted user calls.
fn validate_acceptance_artifact_binding(
    tx: &Transaction<'_>,
    swarm_id: &str,
    integration_branch: Option<&str>,
    criterion: &Value,
    evidence: &Value,
    require_binding: bool,
) -> Result<(), RpcError> {
    let deliverable_id_ref = evidence_ref(evidence, &["deliverableId", "deliverable_id"]);
    let digest_ref = evidence_ref(evidence, &["digest", "artifactDigest", "artifact_digest"]);
    let ref_uri_ref = evidence_ref(
        evidence,
        &["refUri", "ref_uri", "commit", "commitSha", "gitRef"],
    );
    let integration_ref = evidence_ref(evidence, &["integrationBranch", "integration_branch"]);
    let has_deliverable_ref =
        deliverable_id_ref.is_some() || digest_ref.is_some() || ref_uri_ref.is_some();
    if !has_deliverable_ref && integration_ref.is_none() {
        if require_binding {
            return Err(invalid(
                "evidence must reference the current deliverable or integrated artifact",
            ));
        }
        return Ok(());
    }
    let linked_task = criterion.get("taskId").and_then(Value::as_str);
    if let Some(wanted_id) = deliverable_id_ref {
        let row: Option<(String, String, Option<String>, Option<String>)> = if let Some(task_id) =
            linked_task
        {
            tx.query_row(
                "SELECT id,task_id,digest,ref_uri FROM deliverables \
                     WHERE id=?1 AND task_id=?2 AND swarm_id=?3",
                params![wanted_id, task_id, swarm_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(internal)?
        } else {
            tx.query_row(
                "SELECT id,task_id,digest,ref_uri FROM deliverables WHERE id=?1 AND swarm_id=?2",
                params![wanted_id, swarm_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(internal)?
        };
        let Some((id, task_id, digest, ref_uri)) = row else {
            return Err(conflict(
                "evidence references an unknown or out-of-scope deliverable",
            ));
        };
        let latest = latest_task_deliverable(tx, &task_id)?;
        match latest {
            Some((latest_id, _, _)) if latest_id == id => {}
            _ => return Err(conflict(
                "evidence references a stale deliverable; evaluate against the current artifact",
            )),
        }
        if let Some(digest_ref) = digest_ref {
            if digest.as_deref() != Some(digest_ref) {
                return Err(conflict(
                    "evidence digest does not match the current deliverable",
                ));
            }
        }
        if let Some(ref_uri_ref) = ref_uri_ref {
            if !ref_uri_matches(ref_uri.as_deref(), ref_uri_ref) {
                return Err(conflict(
                    "evidence refUri does not match the current deliverable",
                ));
            }
        }
    } else if digest_ref.is_some() || ref_uri_ref.is_some() {
        let candidates = if let Some(task_id) = linked_task {
            latest_task_deliverable(tx, task_id)?
                .into_iter()
                .collect::<Vec<_>>()
        } else {
            latest_swarm_deliverables(tx, swarm_id)?
        };
        if candidates.is_empty() {
            return Err(conflict(
                "no current deliverable exists to bind acceptance evidence",
            ));
        }
        let matched = candidates.iter().any(|(_, digest, ref_uri)| {
            digest_ref
                .map(|d| digest.as_deref() == Some(d))
                .unwrap_or(true)
                && ref_uri_ref
                    .map(|r| ref_uri_matches(ref_uri.as_deref(), r))
                    .unwrap_or(true)
        });
        if !matched {
            return Err(conflict(
                "evidence references a stale or non-current artifact",
            ));
        }
    }
    if let Some(branch) = integration_ref {
        validate_integration_branch_binding(tx, swarm_id, integration_branch, linked_task, branch)?;
    }
    Ok(())
}

/// Structured evidence may not be marked "satisfied" while carrying failed or
/// unverified verification checks. String summaries like `tests: "pass"` remain
/// compatible; explicit check objects and booleans are enforced.
fn failed_or_unverified_evidence(value: &Value, path: &str) -> Option<String> {
    match value {
        Value::Object(map) => {
            for (key, item) in map {
                let p = format!("{path}.{key}");
                if matches!(key.as_str(), "verified" | "passed" | "ok" | "success") && item == &Value::Bool(false) {
                    return Some(p);
                }
                if matches!(key.as_str(), "unverified" | "blocked" | "skipped") && item == &Value::Bool(true) {
                    return Some(p);
                }
                if matches!(key.as_str(), "status" | "result" | "verdict" | "outcome") {
                    if let Some(word) = item.as_str() {
                        if matches!(word.to_ascii_lowercase().as_str(),
                            "failed" | "failure" | "error" | "unverified" | "notrun" | "not_run" | "blocked" | "pending")
                        {
                            return Some(p);
                        }
                    }
                }
                if let Some(found) = failed_or_unverified_evidence(item, &p) { return Some(found); }
            }
            None
        }
        Value::Array(items) => items.iter().enumerate()
            .find_map(|(i, item)| failed_or_unverified_evidence(item, &format!("{path}[{i}]"))),
        _ => None,
    }
}

fn evaluate_acceptance(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
    via_agent: bool,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let criterion_id = req_str(object, "criterionId")?;
    let status = match req_str(object, "status")? {
        "pending" => "pending",
        "satisfied" => "satisfied",
        "failed" => "failed",
        "blocked" => "blocked",
        other => return Err(invalid(format!("unknown criterion status {other:?}"))),
    };
    let evaluated_by = opt_str(object, "evaluatedBy").unwrap_or("user");
    let evidence = object.get("evidence").cloned().unwrap_or_else(|| json!({}));
    let (acceptance_json, integration_branch): (String, Option<String>) = tx
        .query_row(
            "SELECT acceptance_json,integration_branch FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?
        .ok_or_else(|| not_found("swarm not found"))?;
    let criteria: Vec<Value> = serde_json::from_str(&acceptance_json).unwrap_or_default();
    let criterion = criteria
        .iter()
        .find(|c| c.get("id").and_then(Value::as_str) == Some(criterion_id))
        .cloned()
        .ok_or_else(|| not_found("acceptance criterion not found"))?;
    let evaluated_is_user = evaluated_by == "user";
    let member: Option<(String, String)> = tx
        .query_row(
            "SELECT role,capabilities_json FROM swarm_members WHERE id=?1 AND swarm_id=?2",
            params![evaluated_by, swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    if via_agent && member.is_none() {
        return Err(RpcError::new(
            ErrorCode::Forbidden,
            "evaluating member is not a member of this swarm",
        ));
    }
    // Member evaluations (including every agent.call) must come from an independent reviewer/
    // evaluator. Trusted direct user RPCs (evaluatedBy "user"/default) stay authoritative, and
    // legacy non-member labels keep their prior behavior for compatibility.
    let enforce_independent_member = via_agent || (!evaluated_is_user && member.is_some());
    if enforce_independent_member {
        if let Some((role, capabilities_json)) = &member {
            if !member_has_reviewer_authority(role, capabilities_json) {
                return Err(conflict(
                    "acceptance evaluation requires independent reviewer/evaluator authority",
                ));
            }
        }
        let linked_task = criterion.get("taskId").and_then(Value::as_str);
        if let Some(task_id) = linked_task {
            let assignee: Option<String> = tx
                .query_row(
                    "SELECT assignee_member_id FROM tasks WHERE id=?1",
                    params![task_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(internal)?
                .flatten();
            if assignee.as_deref() == Some(evaluated_by) {
                return Err(conflict(
                    "task implementer cannot evaluate their own acceptance criterion",
                ));
            }
            let attempted: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM task_attempts WHERE task_id=?1 AND member_id=?2",
                    params![task_id, evaluated_by],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if attempted > 0 {
                return Err(conflict(
                    "a member who attempted the task cannot independently evaluate its acceptance criterion",
                ));
            }
            let delivered: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM deliverables WHERE task_id=?1 AND member_id=?2",
                    params![task_id, evaluated_by],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if delivered > 0 {
                return Err(conflict(
                    "a member who produced the task deliverable cannot independently evaluate its acceptance criterion",
                ));
            }
        } else {
            let assigned: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM tasks WHERE swarm_id=?1 AND assignee_member_id=?2",
                    params![swarm_id, evaluated_by],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            let attempted: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM task_attempts a JOIN tasks t ON t.id=a.task_id \
                     WHERE t.swarm_id=?1 AND a.member_id=?2",
                    params![swarm_id, evaluated_by],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            let delivered: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM deliverables d JOIN tasks t ON t.id=d.task_id \
                     WHERE t.swarm_id=?1 AND d.member_id=?2",
                    params![swarm_id, evaluated_by],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if assigned > 0 || attempted > 0 || delivered > 0 {
                return Err(conflict(
                    "an implementation member cannot evaluate the global acceptance criterion they implemented",
                ));
            }
        }
    }
    // Criteria agreed to be confirmed by the user cannot be satisfied by an agent/reviewer or
    // any non-user label; only the trusted direct user RPC path counts as confirmation.
    if status == "satisfied"
        && criterion_requires_user_confirmation(&criterion)
        && !evaluated_is_user
    {
        return Err(conflict(
            "acceptance criterion requires explicit user confirmation and cannot be self-evaluated by an agent",
        ));
    }
    if status != "pending" {
        let strict_evidence = via_agent || enforce_independent_member;
        if strict_evidence && evidence_is_empty(&evidence) {
            return Err(invalid(
                "acceptance evaluation requires non-empty evidence bound to the current artifact",
            ));
        }
        if status == "satisfied" && strict_evidence {
            if let Some(path) = failed_or_unverified_evidence(&evidence, "evidence") {
                return Err(conflict(format!(
                    "cannot mark criterion satisfied: verification evidence is failed or unverified at {path}"
                )));
            }
        }
        if strict_evidence || evaluated_is_user || member.is_some() {
            // For trusted user calls without artifact references we retain compatibility with
            // explicit minimal confirmations; explicit stale references are always rejected.
            validate_acceptance_artifact_binding(
                tx,
                swarm_id,
                integration_branch.as_deref(),
                &criterion,
                &evidence,
                strict_evidence,
            )?;
        }
    }
    tx.execute(
        "INSERT INTO acceptance_states(swarm_id,criterion_id,status,evidence_json,updated_by,updated_at_ms) \
         VALUES(?1,?2,?3,?4,?5,?6) \
         ON CONFLICT(swarm_id,criterion_id) DO UPDATE SET status=excluded.status, \
         evidence_json=excluded.evidence_json, updated_by=excluded.updated_by, updated_at_ms=excluded.updated_at_ms",
        params![swarm_id, criterion_id, status, evidence.to_string(), evaluated_by, now_ms],
    )
    .map_err(tx_err)?;
    let mut events = vec![NewEvent::new(
        "acceptance.updated",
        json!({
            "swarmId": swarm_id,
            "criterionId": criterion_id,
            "status": status,
            "evaluatedBy": evaluated_by,
            "evidence": evidence,
            "requiresUserConfirmation": criterion_requires_user_confirmation(&criterion),
        }),
    )];
    check_swarm_completion(tx, &swarm_id, now_ms, &mut events)?;
    Ok((
        json!({ "swarmId": swarm_id, "criterionId": criterion_id, "status": status }),
        events,
    ))
}

pub(crate) fn check_swarm_completion(
    tx: &Transaction<'_>,
    swarm_id: &str,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<(), RpcError> {
    let (state, state_of) = {
        let row = tx
            .query_row(
                "SELECT state FROM swarms WHERE id=?1",
                params![swarm_id],
                |r| r.get::<_, String>(0),
            )
            .map_err(internal)?;
        (row.clone(), row)
    };
    let _ = state_of;
    if state != "running" {
        return Ok(());
    }
    let acceptance_json: String = tx
        .query_row(
            "SELECT acceptance_json FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let criteria: Vec<Value> = serde_json::from_str(&acceptance_json).unwrap_or_default();
    let required: Vec<String> = criteria
        .iter()
        .filter(|c| c.get("required").and_then(Value::as_bool).unwrap_or(true))
        .filter_map(|c| c.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();
    let all_criteria_satisfied = required.iter().all(|id| {
        tx.query_row(
            "SELECT status FROM acceptance_states WHERE swarm_id=?1 AND criterion_id=?2",
            params![swarm_id, id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
        .as_deref()
            == Some("satisfied")
    });
    let incomplete_tasks: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE swarm_id=?1 AND status NOT IN ('completed','cancelled')",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let active_children: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM swarms WHERE parent_swarm_id=?1 \
             AND state NOT IN ('completed','failed','cancelled')",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let open_delegations: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM delegations WHERE parent_swarm_id=?1 \
             AND status IN ('active','rework')",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    // Completed branchful tasks must have their latest integration merged; an unmerged or
    // conflicted integration keeps the Swarm incomplete until repaired and integrated.
    let unintegrated_tasks: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM tasks t WHERE t.swarm_id=?1 AND t.status='completed' \
             AND t.branch IS NOT NULL AND ( \
               SELECT q.status FROM integration_queue q WHERE q.task_id=t.id \
               ORDER BY q.id DESC LIMIT 1) IS NOT 'merged'",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if all_criteria_satisfied
        && incomplete_tasks == 0
        && active_children == 0
        && open_delegations == 0
        && unintegrated_tasks == 0
        && !criteria.is_empty()
    {
        tx.execute(
            "UPDATE swarms SET state='completed', updated_at_ms=?1 WHERE id=?2",
            params![now_ms, swarm_id],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "swarm.completed",
            json!({ "swarmId": swarm_id, "criteria": required }),
        ));
    }
    Ok(())
}

fn send_message(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    swarm_state(tx, swarm_id)?;
    let intent = req_str(object, "intent")?;
    if !matches!(
        intent,
        "request" | "reply" | "notification" | "proposal" | "decision" | "context_ref" | "ack"
    ) {
        return Err(invalid(format!("unknown message intent {intent:?}")));
    }
    let idempotency = opt_str(object, "idempotencyKey");
    if let Some(key) = idempotency {
        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM messages WHERE swarm_id=?1 AND idempotency_key=?2",
                params![swarm_id, key],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        if let Some(existing) = existing {
            return Ok((
                json!({ "messageId": existing, "duplicate": true }),
                Vec::new(),
            ));
        }
    }
    let sender = opt_str(object, "senderMemberId");
    let recipient = opt_str(object, "recipientMemberId");
    let group = opt_str(object, "groupName");
    if recipient.is_none() && group.is_none() {
        return Err(invalid("message requires recipientMemberId or groupName"));
    }
    for (label, member) in [("sender", sender), ("recipient", recipient)] {
        let Some(member) = member else { continue };
        let ok: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM swarm_members WHERE id=?1 AND swarm_id=?2",
                params![member, swarm_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if ok == 0 {
            return Err(not_found(format!("{label} member not found in swarm")));
        }
    }
    let payload = object.get("payload").cloned().unwrap_or_else(|| json!({}));
    let id = format!("msg-{}", uuid_v4());
    let expires_at = object.get("expiresAtMs").and_then(Value::as_i64);
    tx.execute(
        "INSERT INTO messages(id,swarm_id,task_id,sender_member_id,recipient_member_id,group_name,intent,\
         correlation_id,payload_json,priority,idempotency_key,status,created_at_ms,expires_at_ms) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'queued',?12,?13)",
        params![
            id,
            swarm_id,
            opt_str(object, "taskId"),
            sender,
            recipient,
            group,
            intent,
            opt_str(object, "correlationId"),
            payload.to_string(),
            opt_i64(object, "priority", 0)?,
            idempotency,
            now_ms,
            expires_at
        ],
    )
    .map_err(tx_err)?;
    let events = vec![NewEvent::new(
        "message.sent",
        json!({
            "messageId": id,
            "swarmId": swarm_id,
            "intent": intent,
            "senderMemberId": sender,
            "recipientMemberId": recipient,
            "groupName": group,
            "correlationId": opt_str(object, "correlationId"),
            "taskId": opt_str(object, "taskId"),
        }),
    )];
    Ok((json!({ "messageId": id, "duplicate": false }), events))
}

fn message_context(
    tx: &Transaction<'_>,
    message_id: &str,
    member_id: &str,
) -> Result<(String, Option<String>, String, Option<i64>), RpcError> {
    let row: Option<(String, Option<String>, String, Option<i64>)> = tx
        .query_row(
            "SELECT swarm_id,recipient_member_id,status,expires_at_ms FROM messages WHERE id=?1 \
             AND sender_member_id IS NOT ('owner:' || swarm_id)",
            params![message_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((swarm_id, recipient, status, expires_at_ms)) = row else {
        return Err(not_found("message not found"));
    };
    let member_exists: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM swarm_members WHERE id=?1 AND swarm_id=?2",
            params![member_id, swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if member_exists == 0 {
        return Err(not_found("member not found in swarm"));
    }
    if let Some(recipient) = &recipient {
        if recipient != member_id {
            return Err(conflict("message is addressed to another member"));
        }
    }
    Ok((swarm_id, recipient, status, expires_at_ms))
}

fn deliver_message(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let message_id = req_str(object, "messageId")?;
    let member_id = req_str(object, "memberId")?;
    let (swarm_id, _recipient, status, expires_at_ms) = message_context(tx, message_id, member_id)?;
    if matches!(status.as_str(), "queued" | "delivered")
        && expires_at_ms.map(|at| at < now_ms).unwrap_or(false)
    {
        tx.execute(
            "UPDATE messages SET status='expired' WHERE id=?1",
            params![message_id],
        )
        .map_err(tx_err)?;
        return Ok((
            json!({
                "messageId": message_id,
                "status": "expired",
                "expired": true,
                "duplicate": false,
            }),
            vec![NewEvent::new(
                "message.expired",
                json!({
                    "messageId": message_id,
                    "swarmId": swarm_id,
                    "reason": "expired before delivery",
                }),
            )],
        ));
    }
    match status.as_str() {
        "queued" => {
            tx.execute(
                "UPDATE messages SET status='delivered' WHERE id=?1",
                params![message_id],
            )
            .map_err(tx_err)?;
            Ok((
                json!({
                    "messageId": message_id,
                    "status": "delivered",
                    "expired": false,
                    "duplicate": false,
                }),
                vec![NewEvent::new(
                    "message.delivered",
                    json!({
                        "messageId": message_id,
                        "swarmId": swarm_id,
                        "recipientMemberId": member_id,
                    }),
                )],
            ))
        }
        "delivered" | "processed" | "rejected" => Ok((
            json!({
                "messageId": message_id,
                "status": status,
                "expired": false,
                "duplicate": true,
            }),
            Vec::new(),
        )),
        "expired" => Ok((
            json!({
                "messageId": message_id,
                "status": "expired",
                "expired": true,
                "duplicate": true,
            }),
            Vec::new(),
        )),
        other => Err(conflict(format!("message is in unexpected state {other}"))),
    }
}

fn ack_message(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let message_id = req_str(object, "messageId")?;
    let member_id = req_str(object, "memberId")?;
    let target = match opt_str(object, "status").unwrap_or("processed") {
        "processed" => "processed",
        "rejected" => "rejected",
        other => return Err(invalid(format!("unknown acknowledgement status {other:?}"))),
    };
    let (swarm_id, _recipient, status, expires_at_ms) = message_context(tx, message_id, member_id)?;
    if status == "expired"
        || (status == "delivered" && expires_at_ms.map(|at| at < now_ms).unwrap_or(false))
    {
        if status == "delivered" {
            tx.execute(
                "UPDATE messages SET status='expired' WHERE id=?1",
                params![message_id],
            )
            .map_err(tx_err)?;
        }
        return Err(conflict("message has expired"));
    }
    match status.as_str() {
        "delivered" => {
            tx.execute(
                "UPDATE messages SET status=?1 WHERE id=?2",
                params![target, message_id],
            )
            .map_err(tx_err)?;
            let kind = if target == "processed" {
                "message.processed"
            } else {
                "message.rejected"
            };
            Ok((
                json!({
                    "messageId": message_id,
                    "status": target,
                    "duplicate": false,
                }),
                vec![NewEvent::new(
                    kind,
                    json!({
                        "messageId": message_id,
                        "swarmId": swarm_id,
                        "memberId": member_id,
                        "reason": opt_str(object, "reason"),
                    }),
                )],
            ))
        }
        "processed" | "rejected" if status == target => Ok((
            json!({
                "messageId": message_id,
                "status": status,
                "duplicate": true,
            }),
            Vec::new(),
        )),
        "processed" | "rejected" => Err(conflict("message already has a terminal decision")),
        "queued" => Err(conflict("message must be delivered before acknowledgement")),
        other => Err(conflict(format!("message is in unexpected state {other}"))),
    }
}

fn expire_message(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let message_id = req_str(object, "messageId")?;
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT swarm_id,status FROM messages WHERE id=?1",
            params![message_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((swarm_id, status)) = row else {
        return Err(not_found("message not found"));
    };
    match status.as_str() {
        "processed" | "rejected" => {
            Err(conflict("cannot expire a message that was already decided"))
        }
        "expired" => Ok((
            json!({ "messageId": message_id, "status": "expired", "duplicate": true }),
            Vec::new(),
        )),
        _ => {
            tx.execute(
                "UPDATE messages SET status='expired' WHERE id=?1",
                params![message_id],
            )
            .map_err(tx_err)?;
            let reason = opt_str(object, "reason").unwrap_or("revoked by user");
            let _ = now_ms;
            Ok((
                json!({ "messageId": message_id, "status": "expired", "duplicate": false }),
                vec![NewEvent::new(
                    "message.expired",
                    json!({
                        "messageId": message_id,
                        "swarmId": swarm_id,
                        "reason": reason,
                    }),
                )],
            ))
        }
    }
}

fn proposal_kind_valid(kind: &str) -> bool {
    matches!(
        kind,
        "share_context"
            | "report_blocker"
            | "report_risk"
            | "propose_task"
            | "propose_split"
            | "request_help"
            | "request_takeover"
            | "request_release"
            | "missing_acceptance"
    )
}

fn proposal_terminal(status: &str) -> bool {
    !matches!(status, "open" | "deferred")
}

fn list_proposals(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let status_filter = opt_str(object, "status");
    let proposer = opt_str(object, "proposerMemberId");
    let task_id = opt_str(object, "taskId");
    if !swarm_exists_conn(conn, swarm_id)? {
        return Err(not_found("swarm not found"));
    }
    let rows: Vec<(String, String)> = {
        let mut stmt = conn
            .prepare(
                "SELECT id,payload_json FROM messages WHERE swarm_id=?1 AND intent='proposal' \
                 ORDER BY created_at_ms ASC, id ASC",
            )
            .map_err(internal)?;
        let mapped = stmt
            .query_map(params![swarm_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        mapped
    };
    let mut proposals = Vec::new();
    for (id, raw) in rows {
        let mut doc: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        if doc["recordType"].as_str() == Some("dispute") {
            continue;
        }
        if let Some(obj) = doc.as_object_mut() {
            obj.entry("proposalId".to_string())
                .or_insert_with(|| Value::String(id));
        }
        if let Some(status) = status_filter {
            if doc["status"].as_str() != Some(status) {
                continue;
            }
        }
        if let Some(proposer) = proposer {
            if doc["proposerMemberId"].as_str() != Some(proposer) {
                continue;
            }
        }
        if let Some(task_id) = task_id {
            let matches_main = doc["taskId"].as_str() == Some(task_id);
            let matches_related = doc["relatedTaskIds"]
                .as_array()
                .map(|rows| rows.iter().any(|v| v.as_str() == Some(task_id)))
                .unwrap_or(false);
            if !matches_main && !matches_related {
                continue;
            }
        }
        proposals.push(doc);
    }
    Ok(json!({ "swarmId": swarm_id, "proposals": proposals }))
}

fn swarm_exists_conn(conn: &Connection, id: &str) -> Result<bool, RpcError> {
    conn.query_row(
        "SELECT COUNT(*) FROM swarms WHERE id=?1",
        params![id],
        |r| r.get::<_, i64>(0),
    )
    .map(|n| n > 0)
    .map_err(internal)
}

fn create_proposal(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    swarm_state(tx, swarm_id)?;
    let proposer = req_str(object, "proposerMemberId")?;
    let proposer_exists: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM swarm_members WHERE id=?1 AND swarm_id=?2",
            params![proposer, swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if proposer_exists == 0 {
        return Err(not_found("proposer member not found in swarm"));
    }
    let kind = req_str(object, "kind")?;
    if !proposal_kind_valid(kind) {
        return Err(invalid(format!("unknown proposal kind {kind:?}")));
    }
    let payload = object.get("payload").cloned().unwrap_or_else(|| json!({}));
    if !payload.is_object() {
        return Err(invalid("proposal payload must be an object"));
    }
    let is_risk_report = kind == "report_risk";
    let priority = if is_risk_report {
        opt_i64(object, "priority", 10)?.max(10)
    } else {
        opt_i64(object, "priority", 0)?
    };
    let task_id = opt_str(object, "taskId").map(str::to_string);
    let related = string_list(object.get("relatedTaskIds"), "relatedTaskIds")?;
    for id in task_id.iter().chain(related.iter()) {
        let exists: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM tasks WHERE id=?1 AND swarm_id=?2",
                params![id, swarm_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if exists == 0 {
            return Err(not_found(format!("task {id} not found in swarm")));
        }
    }
    let budget = tx
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM runtime_meta WHERE key='proactive_message_budget'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(internal)?
        .unwrap_or(0);
    if !is_risk_report && budget > 0 {
        let used: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE swarm_id=?1 AND intent='proposal'",
                params![swarm_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if used >= budget {
            return Err(conflict(format!(
                "proactive proposal budget exhausted ({used}/{budget})"
            )));
        }
    }
    let reasoning_budget: f64 = tx
        .query_row(
            "SELECT value FROM runtime_meta WHERE key='proactive_reasoning_budget_cny'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(internal)?
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.0);
    if !is_risk_report && reasoning_budget > 0.0 {
        let requested = payload
            .get("estimatedCostCny")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let prior: Vec<String> = {
            let mut stmt = tx
                .prepare(
                    "SELECT payload_json FROM messages WHERE swarm_id=?1 AND intent='proposal'",
                )
                .map_err(internal)?;
            let rows = stmt
                .query_map(params![swarm_id], |r| r.get::<_, String>(0))
                .map_err(internal)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(internal)?;
            rows
        };
        let used: f64 = prior
            .iter()
            .filter_map(|raw| serde_json::from_str::<Value>(raw).ok())
            .filter_map(|doc| doc["payload"]["estimatedCostCny"].as_f64())
            .sum();
        if requested > 0.0 && used + requested > reasoning_budget + 1e-9 {
            return Err(conflict(format!(
                "proactive reasoning budget exceeded (used {used:.2}, requested {requested:.2}, budget {reasoning_budget:.2} CNY)"
            )));
        }
    }
    // Workspace feature unification can enable serde_json/preserve_order.
    // Object insertion order, including nested fields, is not proposal identity.
    let mut canonical = payload.clone();
    canonical.sort_all_objects();
    let digest_input = format!(
        "{kind}|{}|{}|{}",
        task_id.as_deref().unwrap_or(""),
        related.join(","),
        canonical
    );
    let digest = crate::objects::sha256_hex(digest_input.as_bytes());
    let idempotency = opt_str(object, "idempotencyKey");
    if let Some(key) = idempotency {
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT id,payload_json FROM messages WHERE swarm_id=?1 AND idempotency_key=?2 AND intent='proposal'",
                params![swarm_id, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(internal)?;
        if let Some((existing_id, raw)) = existing {
            let doc: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
            return Ok((
                json!({
                    "proposalId": existing_id,
                    "status": doc["status"],
                    "duplicate": true,
                }),
                Vec::new(),
            ));
        }
    }
    // Deduplicate identical proposals by content digest + kind + task association.
    let existing: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id,payload_json FROM messages WHERE swarm_id=?1 AND intent='proposal' \
                 ORDER BY created_at_ms DESC, id DESC LIMIT 500",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![swarm_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    for (existing_id, raw) in existing {
        let doc: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        if doc["contentDigest"].as_str() != Some(digest.as_str())
            || doc["kind"].as_str() != Some(kind)
            || doc["taskId"].as_str() != task_id.as_deref()
        {
            continue;
        }
        let status = doc["status"].as_str().unwrap_or("open");
        if status == "rejected" {
            continue;
        }
        return Ok((
            json!({
                "proposalId": existing_id,
                "status": status,
                "mergedInto": doc.get("mergedInto").cloned().unwrap_or(Value::Null),
                "duplicate": true,
            }),
            Vec::new(),
        ));
    }
    let proposal_id = format!("prop-{}", uuid_v4());
    let doc = json!({
        "proposalId": proposal_id,
        "swarmId": swarm_id,
        "kind": kind,
        "proposerMemberId": proposer,
        "taskId": task_id,
        "relatedTaskIds": related,
        "payload": payload,
        "contentDigest": digest,
        "priority": priority,
        "highPriority": is_risk_report,
        "status": "open",
        "createdAtMs": now_ms,
        "updatedAtMs": now_ms,
        "decidedBy": Value::Null,
        "decision": Value::Null,
        "reason": Value::Null,
        "mergedInto": Value::Null,
        "mergedProposals": [],
        "result": Value::Null,
    });
    tx.execute(
        "INSERT INTO messages(id,swarm_id,task_id,sender_member_id,recipient_member_id,group_name,intent,\
         correlation_id,payload_json,priority,idempotency_key,status,created_at_ms,expires_at_ms) \
         VALUES(?1,?2,?3,?4,NULL,'coordinator','proposal',?5,?6,?7,?8,'queued',?9,NULL)",
        params![
            proposal_id,
            swarm_id,
            task_id,
            proposer,
            format!("proposal:{digest}"),
            doc.to_string(),
            priority,
            idempotency,
            now_ms
        ],
    )
    .map_err(tx_err)?;
    // Route the shared context/proposal to members owning related tasks without
    // broadcasting the whole session to unrelated members.
    let mut notify_targets: Vec<String> = Vec::new();
    for related_id in task_id.iter().chain(related.iter()) {
        let mut stmt = tx
            .prepare(
                "SELECT DISTINCT assignee_member_id FROM tasks \
                 WHERE id=?1 AND assignee_member_id IS NOT NULL \
                 UNION SELECT DISTINCT member_id FROM task_leases \
                 WHERE task_id=?1 AND status='active'",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![related_id], |r| r.get::<_, String>(0))
            .map_err(internal)?;
        for row in rows {
            let member = row.map_err(internal)?;
            if member != proposer && !notify_targets.contains(&member) {
                notify_targets.push(member);
            }
        }
    }
    let mut routed = Vec::new();
    for member in notify_targets {
        let message_id = format!("msg-{}", uuid_v4());
        let mut routed_payload = payload.clone();
        let meta = json!({
            "proposalId": proposal_id,
            "kind": kind,
            "taskId": task_id,
            "relatedTaskIds": related,
        });
        if let (Some(target), Some(extra)) = (routed_payload.as_object_mut(), meta.as_object()) {
            for (key, value) in extra {
                target.entry(key.clone()).or_insert_with(|| value.clone());
            }
        } else {
            routed_payload = json!({"proposal": routed_payload, "meta": meta});
        }
        tx.execute(
            "INSERT INTO messages(id,swarm_id,task_id,sender_member_id,recipient_member_id,group_name,intent,\
             correlation_id,payload_json,priority,idempotency_key,status,created_at_ms,expires_at_ms) \
             VALUES(?1,?2,?3,?4,?5,NULL,'context_ref',?6,?7,?8,?9,'queued',?10,NULL)",
            params![
                message_id,
                swarm_id,
                task_id,
                proposer,
                member,
                proposal_id,
                routed_payload.to_string(),
                priority,
                format!("{proposal_id}:notify:{member}"),
                now_ms
            ],
        )
        .map_err(tx_err)?;
        routed.push(member);
    }
    let event = NewEvent::new(
        "proposal.created",
        json!({
            "proposalId": proposal_id,
            "swarmId": swarm_id,
            "kind": kind,
            "proposerMemberId": proposer,
            "taskId": task_id,
            "relatedTaskIds": related,
            "contentDigest": digest,
            "priority": priority,
            "highPriority": is_risk_report,
            "status": "open",
            "routedMembers": routed,
        }),
    );
    Ok((
        json!({
            "proposalId": proposal_id,
            "status": "open",
            "duplicate": false,
            "priority": priority,
            "highPriority": is_risk_report,
            "routedMembers": routed,
        }),
        vec![event],
    ))
}

fn load_proposal(
    tx: &Transaction<'_>,
    proposal_id: &str,
) -> Result<(String, String, String, Value), RpcError> {
    let row: Option<(String, String, String, String)> = tx
        .query_row(
            "SELECT swarm_id,status,payload_json,id FROM messages WHERE id=?1 AND intent='proposal'",
            params![proposal_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((swarm_id, message_status, raw, id)) = row else {
        return Err(not_found("proposal not found"));
    };
    let doc: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
    Ok((swarm_id, message_status, raw, doc))
        .map(|(swarm, status, _raw, doc)| (swarm, status, id, doc))
}

fn update_proposal_doc(
    tx: &Transaction<'_>,
    proposal_id: &str,
    doc: &Value,
    message_status: &str,
) -> Result<(), RpcError> {
    tx.execute(
        "UPDATE messages SET payload_json=?1,status=?2 WHERE id=?3",
        params![doc.to_string(), message_status, proposal_id],
    )
    .map_err(tx_err)?;
    Ok(())
}

fn decide_proposal(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let proposal_id = req_str(object, "proposalId")?;
    let decided_by = opt_str(object, "decidedBy").unwrap_or("coordinator");
    let decision = match opt_str(object, "decision").unwrap_or("accept") {
        "accept" => "accept",
        "reject" => "reject",
        "merge" => "merge",
        "mute" => "mute",
        "escalate" => "escalate",
        "defer" => "defer",
        other => return Err(invalid(format!("unknown proposal decision {other:?}"))),
    };
    let (swarm_id, _message_status, _id, mut doc) = load_proposal(tx, proposal_id)?;
    let current_status = doc["status"].as_str().unwrap_or("open").to_string();
    if proposal_terminal(&current_status) {
        return Err(conflict(format!("proposal is already {current_status}")));
    }
    let kind = doc["kind"].as_str().unwrap_or("").to_string();
    let reason = opt_str(object, "reason").map(str::to_string);
    let mut events = Vec::new();
    let mut result = Value::Null;
    let mut merged_into = Value::Null;
    let new_status = match decision {
        "accept" => {
            let payload = doc["payload"].clone();
            match kind.as_str() {
                "propose_task" => {
                    let task = payload
                        .get("task")
                        .cloned()
                        .unwrap_or_else(|| payload.clone());
                    let Some(task_obj) = task.as_object() else {
                        return Err(invalid("propose_task payload.task must be an object"));
                    };
                    let mut task_params = task_obj.clone();
                    task_params.insert("swarmId".into(), json!(swarm_id));
                    let (created, task_events) =
                        create_task(tx, &Value::Object(task_params), now_ms)?;
                    result = created;
                    events.extend(task_events);
                }
                "propose_split" => {
                    let tasks = payload
                        .get("tasks")
                        .cloned()
                        .ok_or_else(|| invalid("propose_split payload.tasks must be an array"))?;
                    let (goal, acceptance_json): (String, String) = tx
                        .query_row(
                            "SELECT goal,acceptance_json FROM swarms WHERE id=?1",
                            params![swarm_id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .map_err(internal)?;
                    let acceptance: Vec<Value> =
                        serde_json::from_str(&acceptance_json).unwrap_or_default();
                    let (planned, plan_events, _) = plan_and_insert_tasks(
                        tx,
                        &swarm_id,
                        &goal,
                        &acceptance,
                        Some(&tasks),
                        PlanMode::Software,
                        now_ms,
                    )?;
                    result = json!({ "tasks": planned });
                    events.extend(plan_events);
                }
                "request_takeover" => {
                    let task_id = payload["taskId"]
                        .as_str()
                        .ok_or_else(|| invalid("request_takeover payload.taskId is required"))?;
                    let to_member = payload["toMemberId"].as_str().ok_or_else(|| {
                        invalid("request_takeover payload.toMemberId is required")
                    })?;
                    let (taken, take_events) = takeover_task(
                        tx,
                        &json!({
                            "taskId": task_id,
                            "toMemberId": to_member,
                            "authorizedBy": decided_by,
                        }),
                        now_ms,
                    )?;
                    result = taken;
                    events.extend(take_events);
                }
                "request_release" => {
                    let lease_id = payload["leaseId"]
                        .as_str()
                        .ok_or_else(|| invalid("request_release payload.leaseId is required"))?;
                    let token = payload["fencingToken"].as_i64().ok_or_else(|| {
                        invalid("request_release payload.fencingToken is required")
                    })?;
                    let (released, release_events) = release_task(
                        tx,
                        &json!({ "leaseId": lease_id, "fencingToken": token }),
                        now_ms,
                    )?;
                    result = released;
                    events.extend(release_events);
                }
                "request_help" if payload.get("task").is_some() => {
                    let Some(task_obj) = payload["task"].as_object() else {
                        return Err(invalid("request_help payload.task must be an object"));
                    };
                    let mut task_params = task_obj.clone();
                    task_params.insert("swarmId".into(), json!(swarm_id));
                    let (created, task_events) =
                        create_task(tx, &Value::Object(task_params), now_ms)?;
                    result = created;
                    events.extend(task_events);
                }
                _ => {
                    result = json!({ "acknowledged": true, "kind": kind });
                }
            }
            "accepted"
        }
        "reject" => "rejected",
        "mute" => "muted",
        "escalate" => "escalated",
        "defer" => "deferred",
        "merge" => {
            let target_id = req_str(object, "mergeIntoProposalId")?;
            if target_id == proposal_id {
                return Err(invalid("a proposal cannot merge into itself"));
            }
            let (_target_swarm, _target_status, _target_id, mut target_doc) =
                load_proposal(tx, target_id)?;
            let target_status = target_doc["status"].as_str().unwrap_or("open");
            if proposal_terminal(target_status) {
                return Err(conflict(format!(
                    "merge target proposal is already {target_status}"
                )));
            }
            let mut merged = target_doc["mergedProposals"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if !merged.iter().any(|v| v.as_str() == Some(proposal_id)) {
                merged.push(json!(proposal_id));
            }
            target_doc["mergedProposals"] = json!(merged);
            target_doc["updatedAtMs"] = json!(now_ms);
            update_proposal_doc(tx, target_id, &target_doc, "queued")?;
            merged_into = json!(target_id);
            "merged"
        }
        _ => unreachable!(),
    };
    doc["status"] = json!(new_status);
    doc["decision"] = json!(decision);
    doc["decidedBy"] = json!(decided_by);
    doc["reason"] = reason.clone().map(Value::String).unwrap_or(Value::Null);
    doc["updatedAtMs"] = json!(now_ms);
    doc["result"] = result.clone();
    doc["mergedInto"] = merged_into.clone();
    let message_status = match new_status {
        "rejected" => "rejected",
        "deferred" => "queued",
        _ => "processed",
    };
    update_proposal_doc(tx, proposal_id, &doc, message_status)?;
    let event_kind = format!(
        "proposal.{}",
        match new_status {
            "accepted" => "accepted",
            "rejected" => "rejected",
            "merged" => "merged",
            "muted" => "muted",
            "escalated" => "escalated",
            "deferred" => "deferred",
            _ => "handled",
        }
    );
    events.insert(
        0,
        NewEvent::new(
            &event_kind,
            json!({
                "proposalId": proposal_id,
                "swarmId": swarm_id,
                "kind": kind,
                "decision": decision,
                "status": new_status,
                "decidedBy": decided_by,
                "reason": reason,
                "mergedInto": merged_into,
                "result": result,
            }),
        ),
    );
    Ok((
        json!({
            "proposalId": proposal_id,
            "status": new_status,
            "decision": decision,
            "mergedInto": merged_into,
            "result": result,
        }),
        events,
    ))
}

fn dispute_category_valid(category: &str) -> bool {
    matches!(
        category,
        "interface" | "technical" | "scope" | "budget" | "permission" | "security" | "risk"
    )
}

fn dispute_requires_user(category: &str) -> bool {
    matches!(
        category,
        "scope" | "budget" | "permission" | "security" | "risk"
    )
}

fn claim_has_objective_evidence(claim: &Value) -> bool {
    claim["evidence"]
        .as_array()
        .map(|items| {
            items.iter().any(|evidence| {
                let kind_ok = evidence["kind"]
                    .as_str()
                    .map(|kind| {
                        matches!(
                            kind,
                            "contract_test"
                                | "test_result"
                                | "data"
                                | "runtime_result"
                                | "approved_constraint"
                        )
                    })
                    .unwrap_or(false);
                let reproducible = evidence["reproducible"].as_bool().unwrap_or(false);
                kind_ok && reproducible
            })
        })
        .unwrap_or(false)
}

fn validate_member_in_swarm(
    tx: &Transaction<'_>,
    swarm_id: &str,
    member_id: &str,
) -> Result<(), RpcError> {
    let exists: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM swarm_members WHERE id=?1 AND swarm_id=?2",
            params![member_id, swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if exists == 0 {
        return Err(not_found("member not found in swarm"));
    }
    Ok(())
}

fn member_in_swarm(
    tx: &Transaction<'_>,
    swarm_id: &str,
    member_id: &str,
) -> Result<bool, RpcError> {
    let exists: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM swarm_members WHERE id=?1 AND swarm_id=?2",
            params![member_id, swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    Ok(exists > 0)
}

fn parse_party_ref(raw: &str) -> Result<(String, String), RpcError> {
    let (swarm_id, member_id) = raw
        .split_once('/')
        .ok_or_else(|| invalid("partyRef must be \"<swarmId>/<memberId>\""))?;
    if swarm_id.is_empty() || member_id.is_empty() {
        return Err(invalid("partyRef must be \"<swarmId>/<memberId>\""));
    }
    Ok((swarm_id.to_string(), member_id.to_string()))
}

/// True if `candidate` is `anchor` or one of its descendants in the swarm lineage.
fn swarm_within_subtree(
    tx: &Transaction<'_>,
    anchor: &str,
    candidate: &str,
) -> Result<bool, RpcError> {
    if anchor == candidate {
        return Ok(true);
    }
    let found: i64 = tx
        .query_row(
            "WITH RECURSIVE chain(id) AS ( \
               SELECT parent_swarm_id FROM swarms WHERE id=?2 AND parent_swarm_id IS NOT NULL \
               UNION ALL \
               SELECT s.parent_swarm_id FROM swarms s JOIN chain c ON s.id=c.id \
               WHERE s.parent_swarm_id IS NOT NULL) \
             SELECT COUNT(*) FROM chain WHERE id=?1",
            params![anchor, candidate],
            |r| r.get(0),
        )
        .map_err(internal)?;
    Ok(found > 0)
}

/// True if `member_id` belongs to `anchor` or any swarm in its subtree.
fn member_within_subtree(
    tx: &Transaction<'_>,
    anchor: &str,
    member_id: &str,
) -> Result<bool, RpcError> {
    let found: i64 = tx
        .query_row(
            "WITH RECURSIVE tree(id) AS ( \
               SELECT ?1 \
               UNION ALL \
               SELECT s.id FROM swarms s JOIN tree t ON s.parent_swarm_id=t.id) \
             SELECT COUNT(*) FROM swarm_members m JOIN tree ON m.swarm_id=tree.id WHERE m.id=?2",
            params![anchor, member_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    Ok(found > 0)
}

fn validate_member_in_subtree(
    tx: &Transaction<'_>,
    anchor: &str,
    member_id: &str,
) -> Result<(), RpcError> {
    if !member_within_subtree(tx, anchor, member_id)? {
        return Err(not_found(
            "member not found within the dispute anchor subtree",
        ));
    }
    Ok(())
}

/// The common-ancestor anchor swarm a dispute is scoped to. Disputes opened for delegated
/// children record `anchorSwarmId`; older records without it anchor at the dispute's own swarm.
fn dispute_anchor(doc: &Value, swarm_id: &str) -> String {
    doc["anchorSwarmId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(swarm_id)
        .to_string()
}

/// All disputing party member ids, combining same-swarm `parties` and delegated `partyRefs`.
fn dispute_party_member_ids(doc: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(parties) = doc["parties"].as_array() {
        for item in parties {
            if let Some(id) = item.as_str() {
                out.push(id.to_string());
            }
        }
    }
    if let Some(refs) = doc["partyRefs"].as_array() {
        for item in refs {
            if let Some(id) = item["memberId"].as_str() {
                out.push(id.to_string());
            }
        }
    }
    out
}

/// Member ids that have implemented any of the disputed tasks (assignee, lease holder, attempt).
fn dispute_task_implementers(
    tx: &Transaction<'_>,
    task_ids: &[String],
) -> Result<Vec<String>, RpcError> {
    let mut out = Vec::new();
    for task_id in task_ids {
        if let Some(assignee) = tx
            .query_row(
                "SELECT assignee_member_id FROM tasks WHERE id=?1",
                params![task_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(internal)?
        {
            if let Some(id) = assignee {
                out.push(id);
            }
        }
        let mut stmt = tx
            .prepare("SELECT DISTINCT member_id FROM task_leases WHERE task_id=?1")
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![task_id], |r| r.get::<_, String>(0))
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        out.extend(rows);
        let mut stmt = tx
            .prepare(
                "SELECT DISTINCT member_id FROM task_attempts WHERE task_id=?1 AND member_id IS NOT NULL",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![task_id], |r| r.get::<_, String>(0))
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        out.extend(rows);
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Returns the coordinator member ids of the anchor swarm. Empty means the anchor has no coordinator.
fn anchor_coordinator_ids(tx: &Transaction<'_>, anchor: &str) -> Result<Vec<String>, RpcError> {
    let mut stmt = tx
        .prepare(
            "SELECT id FROM swarm_members WHERE swarm_id=?1 AND role='coordinator' ORDER BY created_at_ms ASC",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![anchor], |r| r.get::<_, String>(0))
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    Ok(rows)
}

fn list_disputes(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let status_filter = opt_str(object, "status");
    let category_filter = opt_str(object, "category");
    if !swarm_exists_conn(conn, swarm_id)? {
        return Err(not_found("swarm not found"));
    }
    let mut stmt = conn
        .prepare(
            "SELECT payload_json FROM messages WHERE swarm_id=?1 AND correlation_id LIKE 'dispute:%' \
             ORDER BY created_at_ms ASC, id ASC",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![swarm_id], |r| r.get::<_, String>(0))
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    let mut disputes = Vec::new();
    for raw in rows {
        let doc: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        if let Some(status) = status_filter {
            if doc["status"].as_str() != Some(status) {
                continue;
            }
        }
        if let Some(category) = category_filter {
            if doc["category"].as_str() != Some(category) {
                continue;
            }
        }
        disputes.push(doc);
    }
    Ok(json!({ "swarmId": swarm_id, "disputes": disputes }))
}

fn get_dispute(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let dispute_id = req_str(object, "disputeId")?;
    let view = opt_str(object, "view").unwrap_or("full");
    if !matches!(view, "full" | "reviewer") {
        return Err(invalid("view must be 'full' or 'reviewer'"));
    }
    let raw: Option<String> = conn
        .query_row(
            "SELECT payload_json FROM messages WHERE id=?1 AND correlation_id LIKE 'dispute:%'",
            params![dispute_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let Some(raw) = raw else {
        return Err(not_found("dispute not found"));
    };
    let doc: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
    if view == "reviewer" {
        Ok(json!({
            "view": "reviewer",
            "dispute": redact_dispute_for_reviewer(&doc),
        }))
    } else {
        Ok(json!({ "dispute": doc }))
    }
}

/// Builds the L4 reviewer view of a dispute: reproducible evidence survives, but party identities,
/// team references, negotiation dialogue and privately-flagged evidence are redacted (spec030:
/// independent reviewers see redacted evidence, not the authors' private conversation).
fn redact_dispute_for_reviewer(doc: &Value) -> Value {
    let empty = Vec::new();
    let parties = doc["parties"].as_array().unwrap_or(&empty);
    let mut labels: Vec<(String, String)> = Vec::new();
    for (index, party) in parties.iter().enumerate() {
        if let Some(id) = party.as_str() {
            labels.push((id.to_string(), format!("party-{}", index + 1)));
        }
    }
    let base_label = labels.len();
    let mut external_labels = Vec::new();
    for (index, item) in doc["partyRefs"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .enumerate()
    {
        let member = item["memberId"].as_str().unwrap_or("");
        let label = item["label"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| format!("party-{}", base_label + index + 1));
        if !member.is_empty() {
            labels.push((member.to_string(), label.clone()));
        }
        external_labels.push(label);
    }
    let label_of = |member: &str| -> Option<String> {
        labels
            .iter()
            .find(|(id, _)| id == member)
            .map(|(_, l)| l.clone())
    };
    let mut external_author = labels.len();
    let claims: Vec<Value> = doc["claims"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .map(|claim| {
            let mut out = claim.clone();
            if let Some(author) = out["authorMemberId"].as_str() {
                let mapped = match label_of(author) {
                    Some(label) => label,
                    None => {
                        external_author += 1;
                        format!("external-author-{}", external_author)
                    }
                };
                out["authorMemberId"] = json!(mapped);
            }
            if let Some(evidence) = out["evidence"].as_array_mut() {
                for item in evidence.iter_mut() {
                    if item
                        .get("private")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        *item = json!({ "redacted": true, "reason": "private" });
                    } else if let Some(obj) = item.as_object_mut() {
                        for key in ["memberId", "authorMemberId", "collectedBy"] {
                            if obj.get(key).is_some() {
                                obj.insert(key.to_string(), Value::Null);
                            }
                        }
                    }
                }
            }
            out
        })
        .collect();
    let decisions: Vec<Value> = doc["decisions"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .map(|decision| {
            let mut out = decision.clone();
            if let Some(by) = out["decidedBy"].as_str() {
                out["decidedBy"] = json!(label_of(by).unwrap_or_else(|| "redacted".to_string()));
            }
            out["independentReviewerMemberId"] = Value::Null;
            out
        })
        .collect();
    let blocked: Vec<Value> = doc["blockedTasks"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .map(|item| {
            let mut out = item.clone();
            out["swarmId"] = Value::Null;
            out
        })
        .collect();
    let rounds = doc["negotiations"].as_array().map(|a| a.len()).unwrap_or(0);
    let mut party_labels: Vec<String> = parties
        .iter()
        .filter_map(|p| p.as_str())
        .map(|p| label_of(p).unwrap_or_else(|| "party".to_string()))
        .collect();
    // Delegated parties appear under the same opaque label sequence, so a reviewer can correlate
    // claims with parties without learning who or which team they are.
    party_labels.extend(external_labels.iter().cloned());
    json!({
        "recordType": doc["recordType"],
        "disputeId": doc["disputeId"],
        "swarmId": Value::Null,
        "anchorSwarmId": Value::Null,
        "title": doc["title"],
        "category": doc["category"],
        "status": doc["status"],
        "tier": doc["tier"],
        "view": "reviewer",
        "parties": party_labels,
        "partyRefs": external_labels,
        "taskIds": doc["taskIds"],
        "blockedTasks": blocked,
        "claims": claims,
        "negotiations": [],
        "negotiationsRedacted": true,
        "negotiationRounds": rounds,
        "maxNegotiationRounds": doc["maxNegotiationRounds"],
        "decisions": decisions,
        "evidenceVersion": doc["evidenceVersion"],
        "requiresUser": doc["requiresUser"],
        "restoredTasks": doc["restoredTasks"],
        "createdAtMs": doc["createdAtMs"],
        "updatedAtMs": doc["updatedAtMs"],
    })
}

fn load_dispute(tx: &Transaction<'_>, dispute_id: &str) -> Result<(String, Value), RpcError> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM messages WHERE id=?1 AND correlation_id LIKE 'dispute:%'",
            params![dispute_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let Some(raw) = raw else {
        return Err(not_found("dispute not found"));
    };
    let doc: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
    let swarm_id = doc["swarmId"].as_str().unwrap_or("").to_string();
    Ok((swarm_id, doc))
}

fn save_dispute(
    tx: &Transaction<'_>,
    dispute_id: &str,
    doc: &Value,
    message_status: &str,
) -> Result<(), RpcError> {
    tx.execute(
        "UPDATE messages SET payload_json=?1,status=?2 WHERE id=?3",
        params![doc.to_string(), message_status, dispute_id],
    )
    .map_err(tx_err)?;
    Ok(())
}

fn block_tasks_for_dispute(
    tx: &Transaction<'_>,
    swarm_id: &str,
    dispute_id: &str,
    task_ids: &[String],
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<Vec<Value>, RpcError> {
    let mut blocked = Vec::new();
    for task_id in task_ids {
        let row: Option<(String, Option<String>, String)> = tx
            .query_row(
                "SELECT status,lease_id,swarm_id FROM tasks WHERE id=?1",
                params![task_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(internal)?;
        let Some((status, _lease, task_swarm)) = row else {
            return Err(not_found(format!("task {task_id} not found")));
        };
        if matches!(status.as_str(), "completed" | "cancelled" | "blocked") {
            continue;
        }
        let leases: Vec<(String, String)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT lease_id,member_id FROM task_leases WHERE task_id=?1 AND status='active'",
                )
                .map_err(internal)?;
            let rows = stmt
                .query_map(params![task_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(internal)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(internal)?;
            rows
        };
        for (lease_id, member_id) in &leases {
            tx.execute(
                "UPDATE task_leases SET status='revoked', ended_at_ms=?1 WHERE lease_id=?2",
                params![now_ms, lease_id],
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
        }
        tx.execute(
            "UPDATE tasks SET status='blocked', assignee_member_id=NULL, lease_id=NULL, updated_at_ms=?1 WHERE id=?2",
            params![now_ms, task_id],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "task.blocked",
            json!({
                "swarmId": swarm_id,
                "taskSwarmId": task_swarm,
                "taskId": task_id,
                "disputeId": dispute_id,
                "reason": "dispute_open",
                "previousStatus": status,
                "revokedLeases": leases.len(),
            }),
        ));
        blocked.push(json!({
            "taskId": task_id,
            "swarmId": task_swarm,
            "previousStatus": status,
            "revokedLeases": leases.len(),
        }));
    }
    Ok(blocked)
}

/// Restores tasks blocked for a dispute and returns the restored task ids plus the distinct
/// swarm ids that were scheduled. The swarm stored in each blocked record is used so a
/// multi-team dispute restores the task in its own swarm, not in the anchor swarm.
fn restore_tasks_for_dispute(
    tx: &Transaction<'_>,
    swarm_id: &str,
    dispute_id: &str,
    blocked: &[Value],
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<(Vec<String>, Vec<String>), RpcError> {
    let mut restored: Vec<String> = Vec::new();
    let mut scheduled: Vec<String> = Vec::new();
    for item in blocked {
        let Some(task_id) = item["taskId"].as_str() else {
            continue;
        };
        let previous = item["previousStatus"].as_str().unwrap_or("rework");
        let task_swarm = item["swarmId"].as_str().unwrap_or(swarm_id);
        let current: Option<String> = tx
            .query_row(
                "SELECT status FROM tasks WHERE id=?1 AND swarm_id=?2",
                params![task_id, task_swarm],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        if current.as_deref() != Some("blocked") {
            continue;
        }
        let next_status = match previous {
            "assigned" | "in_progress" => "rework",
            "pending" | "ready" | "rework" => previous,
            _ => "rework",
        };
        tx.execute(
            "UPDATE tasks SET status=?1, updated_at_ms=?2 WHERE id=?3 AND swarm_id=?4",
            params![next_status, now_ms, task_id, task_swarm],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "task.unblocked",
            json!({
                "swarmId": swarm_id,
                "taskSwarmId": task_swarm,
                "taskId": task_id,
                "disputeId": dispute_id,
                "status": next_status,
            }),
        ));
        restored.push(task_id.to_string());
        if !scheduled.iter().any(|s| s == task_swarm) {
            scheduled.push(task_swarm.to_string());
        }
    }
    Ok((restored, scheduled))
}

fn open_dispute(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    swarm_state(tx, swarm_id)?;
    let title = req_str(object, "title")?;
    let category = opt_str(object, "category").unwrap_or("technical");
    if !dispute_category_valid(category) {
        return Err(invalid(format!("unknown dispute category {category:?}")));
    }
    let parties = string_list(object.get("parties"), "parties")?;
    for member in &parties {
        validate_member_in_swarm(tx, swarm_id, member)?;
    }
    // Multi-team disputes: partyRefs identify members of delegated child swarms under the same
    // anchor. Membership is validated in the referenced swarm, and every referenced swarm must
    // be within the anchor subtree.
    let party_refs_raw = string_list(object.get("partyRefs"), "partyRefs")?;
    let mut party_refs: Vec<Value> = Vec::new();
    let mut seen_parties: std::collections::HashSet<String> = parties.iter().cloned().collect();
    for (index, raw) in party_refs_raw.iter().enumerate() {
        let (ref_swarm, ref_member) = parse_party_ref(raw)?;
        let exists: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM swarms WHERE id=?1",
                params![ref_swarm],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if exists == 0 {
            return Err(not_found(format!("partyRef swarm {ref_swarm} not found")));
        }
        if !swarm_within_subtree(tx, swarm_id, &ref_swarm)? {
            return Err(conflict(format!(
                "partyRef swarm {ref_swarm} is outside the anchor subtree of {swarm_id}"
            )));
        }
        if !member_in_swarm(tx, &ref_swarm, &ref_member)? {
            return Err(not_found(format!(
                "partyRef member {ref_member} not found in swarm {ref_swarm}"
            )));
        }
        if !seen_parties.insert(ref_member.clone()) {
            return Err(invalid(format!("duplicate party member {ref_member}")));
        }
        party_refs.push(json!({
            "ref": raw,
            "swarmId": ref_swarm,
            "memberId": ref_member,
            "label": format!("party-{}", parties.len() + index + 1),
        }));
    }
    let task_ids = string_list(object.get("taskIds"), "taskIds")?;
    for task_id in &task_ids {
        let row: Option<String> = tx
            .query_row(
                "SELECT swarm_id FROM tasks WHERE id=?1",
                params![task_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        let Some(task_swarm) = row else {
            return Err(not_found(format!("task {task_id} not found")));
        };
        if !swarm_within_subtree(tx, swarm_id, &task_swarm)? {
            return Err(conflict(format!(
                "task {task_id} is outside the anchor subtree of {swarm_id}"
            )));
        }
    }
    let claims_raw = object
        .get("claims")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("claims must be a non-empty array"))?;
    if claims_raw.is_empty() {
        return Err(invalid("claims must be a non-empty array"));
    }
    let mut claims = Vec::new();
    let mut seen_claim_ids = std::collections::HashSet::new();
    for (index, claim) in claims_raw.iter().enumerate() {
        let claim_obj = claim
            .as_object()
            .ok_or_else(|| invalid("claim must be an object"))?;
        let statement = claim_obj
            .get("statement")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| invalid("claim requires non-empty statement"))?;
        let claim_id = claim_obj
            .get("claimId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("c{}", index + 1));
        if !seen_claim_ids.insert(claim_id.clone()) {
            return Err(invalid(format!("duplicate claimId {claim_id}")));
        }
        let author = claim_obj.get("authorMemberId").and_then(Value::as_str);
        if let Some(author) = author {
            validate_member_in_subtree(tx, swarm_id, author)?;
        }
        let evidence = match claim_obj.get("evidence") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => {
                for item in items {
                    if !item.is_object() {
                        return Err(invalid("claim evidence entries must be objects"));
                    }
                }
                items.clone()
            }
            Some(_) => return Err(invalid("claim evidence must be an array")),
        };
        claims.push(json!({
            "claimId": claim_id,
            "authorMemberId": author,
            "statement": statement,
            "evidence": evidence,
            "submittedAtMs": now_ms,
        }));
    }
    let max_rounds = opt_i64(object, "maxNegotiationRounds", 3)?.clamp(1, 10);
    let dispute_id = format!("disp-{}", uuid_v4());
    let block_tasks = object
        .get("blockTasks")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut events = Vec::new();
    let blocked = if block_tasks && !task_ids.is_empty() {
        block_tasks_for_dispute(tx, swarm_id, &dispute_id, &task_ids, now_ms, &mut events)?
    } else {
        Vec::new()
    };
    let doc = json!({
        "recordType": "dispute",
        "disputeId": dispute_id,
        "swarmId": swarm_id,
        "anchorSwarmId": swarm_id,
        "title": title,
        "category": category,
        "status": "open",
        "tier": "L1",
        "parties": parties,
        "partyRefs": party_refs,
        "taskIds": task_ids,
        "blockedTasks": blocked,
        "claims": claims,
        "negotiations": [],
        "maxNegotiationRounds": max_rounds,
        "decisions": [],
        "evidenceVersion": 1,
        "requiresUser": dispute_requires_user(category),
        "createdAtMs": now_ms,
        "updatedAtMs": now_ms,
    });
    tx.execute(
        "INSERT INTO messages(id,swarm_id,task_id,sender_member_id,recipient_member_id,group_name,intent,\
         correlation_id,payload_json,priority,idempotency_key,status,created_at_ms,expires_at_ms) \
         VALUES(?1,?2,NULL,NULL,NULL,'arbitration','proposal',?3,?4,5,NULL,'queued',?5,NULL)",
        params![
            dispute_id,
            swarm_id,
            format!("dispute:{dispute_id}"),
            doc.to_string(),
            now_ms
        ],
    )
    .map_err(tx_err)?;
    events.insert(
        0,
        NewEvent::new(
            "dispute.opened",
            json!({
                "disputeId": dispute_id,
                "swarmId": swarm_id,
                "anchorSwarmId": swarm_id,
                "title": title,
                "category": category,
                "parties": doc["parties"],
                "partyRefCount": party_refs.len(),
                "taskIds": doc["taskIds"],
                "blockedTaskIds": doc["blockedTasks"].as_array().map(|rows| {
                    rows.iter().filter_map(|b| b["taskId"].as_str()).collect::<Vec<_>>()
                }).unwrap_or_default(),
                "requiresUser": doc["requiresUser"],
            }),
        ),
    );
    Ok((
        json!({
            "disputeId": dispute_id,
            "status": "open",
            "tier": "L1",
            "category": category,
            "requiresUser": doc["requiresUser"],
            "anchorSwarmId": swarm_id,
            "partyRefs": party_refs,
            "blockedTasks": doc["blockedTasks"],
            "evidenceVersion": 1,
        }),
        events,
    ))
}

fn add_dispute_evidence(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let dispute_id = req_str(object, "disputeId")?;
    let (swarm_id, mut doc) = load_dispute(tx, dispute_id)?;
    let anchor = dispute_anchor(&doc, &swarm_id);
    if let Some(author) = opt_str(object, "authorMemberId") {
        validate_member_in_subtree(tx, &anchor, author)?;
    }
    let evidence_items: Vec<Value> = match object.get("evidence") {
        Some(Value::Array(items)) => {
            for item in items {
                if !item.is_object() {
                    return Err(invalid("evidence entries must be objects"));
                }
            }
            items.clone()
        }
        Some(value) if value.is_object() => vec![value.clone()],
        _ => return Err(invalid("evidence must be an object or array of objects")),
    };
    let reopen = doc["status"].as_str() == Some("resolved");
    let claim_id = if let Some(claim_id) = opt_str(object, "claimId") {
        let claims = doc["claims"]
            .as_array_mut()
            .ok_or_else(|| internal("bad claims"))?;
        let Some(claim) = claims
            .iter_mut()
            .find(|c| c["claimId"].as_str() == Some(claim_id))
        else {
            return Err(not_found("claim not found in dispute"));
        };
        let evidence = claim["evidence"]
            .as_array_mut()
            .ok_or_else(|| internal("bad evidence"))?;
        evidence.extend(evidence_items);
        claim_id.to_string()
    } else {
        let new_id = format!(
            "c{}",
            doc["claims"].as_array().map(|a| a.len()).unwrap_or(0) + 1
        );
        let statement = opt_str(object, "statement").unwrap_or("additional evidence");
        let author = opt_str(object, "authorMemberId");
        doc["claims"]
            .as_array_mut()
            .ok_or_else(|| internal("bad claims"))?
            .push(json!({
                "claimId": new_id,
                "authorMemberId": author,
                "statement": statement,
                "evidence": evidence_items,
                "submittedAtMs": now_ms,
            }));
        new_id
    };
    let version = doc["evidenceVersion"].as_i64().unwrap_or(1) + 1;
    doc["evidenceVersion"] = json!(version);
    doc["updatedAtMs"] = json!(now_ms);
    if reopen {
        doc["status"] = json!("reopened");
        doc["reopenedAtMs"] = json!(now_ms);
    }
    save_dispute(tx, dispute_id, &doc, "queued")?;
    let mut events = Vec::new();
    if reopen {
        events.push(NewEvent::new(
            "dispute.reopened",
            json!({
                "disputeId": dispute_id,
                "swarmId": swarm_id,
                "claimId": claim_id,
                "evidenceVersion": version,
            }),
        ));
    }
    events.push(NewEvent::new(
        "dispute.evidence_added",
        json!({
            "disputeId": dispute_id,
            "swarmId": swarm_id,
            "claimId": claim_id,
            "evidenceVersion": version,
            "reopened": reopen,
        }),
    ));
    Ok((
        json!({
            "disputeId": dispute_id,
            "claimId": claim_id,
            "evidenceVersion": version,
            "status": doc["status"],
            "reopened": reopen,
        }),
        events,
    ))
}

fn negotiate_dispute(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let dispute_id = req_str(object, "disputeId")?;
    let (swarm_id, mut doc) = load_dispute(tx, dispute_id)?;
    let actor = req_str(object, "actorMemberId")?;
    // L2 is direct negotiation between the related parties only. Unaffiliated members — including
    // other members of a party's swarm and the anchor coordinator — cannot speak for a party.
    if !dispute_party_member_ids(&doc)
        .iter()
        .any(|party| party == actor)
    {
        return Err(RpcError::new(
            ErrorCode::Forbidden,
            "only disputing parties can negotiate this dispute",
        ));
    }
    let position = req_str(object, "position")?;
    let status = doc["status"].as_str().unwrap_or("open");
    if matches!(status, "resolved") {
        return Err(conflict(
            "dispute is resolved; record new evidence to reopen",
        ));
    }
    let max_rounds = doc["maxNegotiationRounds"].as_i64().unwrap_or(3) as usize;
    let rounds = doc["negotiations"].as_array().map(|a| a.len()).unwrap_or(0);
    if rounds >= max_rounds {
        return Err(conflict(format!(
            "negotiation rounds exhausted ({rounds}/{max_rounds}); escalate"
        )));
    }
    let round = rounds + 1;
    doc["negotiations"]
        .as_array_mut()
        .ok_or_else(|| internal("bad negotiations"))?
        .push(json!({
            "round": round,
            "actorMemberId": actor,
            "position": position,
            "atMs": now_ms,
        }));
    doc["status"] = json!("negotiating");
    doc["tier"] = json!("L2");
    doc["updatedAtMs"] = json!(now_ms);
    save_dispute(tx, dispute_id, &doc, "queued")?;
    Ok((
        json!({
            "disputeId": dispute_id,
            "status": "negotiating",
            "round": round,
            "maxRounds": max_rounds,
        }),
        vec![NewEvent::new(
            "dispute.negotiated",
            json!({
                "disputeId": dispute_id,
                "swarmId": swarm_id,
                "round": round,
                "maxRounds": max_rounds,
                "actorMemberId": actor,
            }),
        )],
    ))
}

fn decide_dispute(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let dispute_id = req_str(object, "disputeId")?;
    let (swarm_id, mut doc) = load_dispute(tx, dispute_id)?;
    let tier = req_str(object, "tier")?;
    if !matches!(tier, "L1" | "L2" | "L3" | "L4" | "L5") {
        return Err(invalid("tier must be L1..L5"));
    }
    // Arbitration settles the disagreement; it never widens authority. Any parameter that would
    // grant capabilities, directories, tools or raise a policy is rejected outright.
    for key in [
        "allowedCapabilities",
        "grantCapabilities",
        "allowedDirs",
        "grantDirs",
        "allowedTools",
        "grantTools",
        "grantPermissions",
        "policyElevation",
        "elevatePolicy",
        "elevatePermissions",
    ] {
        if object
            .get(key)
            .map(|value| !value.is_null())
            .unwrap_or(false)
        {
            return Err(invalid(format!(
                "arbitration cannot elevate policy: {key:?} is not a dispute.decide parameter"
            )));
        }
    }
    let anchor = dispute_anchor(&doc, &swarm_id);
    let status = doc["status"].as_str().unwrap_or("open");
    if status == "resolved" {
        return Err(conflict(
            "dispute is already resolved; record new evidence to reopen",
        ));
    }
    if let Some(expected) = object.get("evidenceVersion") {
        let expected = expected
            .as_i64()
            .ok_or_else(|| invalid("evidenceVersion must be an integer"))?;
        if expected != doc["evidenceVersion"].as_i64().unwrap_or(1) {
            return Err(conflict("evidenceVersion is stale; reload dispute"));
        }
    }
    let requires_user = doc["requiresUser"].as_bool().unwrap_or(false);
    if requires_user && tier != "L5" {
        return Err(conflict(
            "scope/permission/budget/security/risk disputes require user decision (L5)",
        ));
    }
    let decision = opt_str(object, "decision").unwrap_or("upheld");
    if !matches!(decision, "upheld" | "compromise" | "dismissed" | "finding") {
        return Err(invalid(
            "decision must be upheld|compromise|dismissed|finding",
        ));
    }
    let decided_by = opt_str(object, "decidedBy").unwrap_or("user");
    let reason = req_str(object, "reason")?;
    let chosen_claim_id = opt_str(object, "chosenClaimId");
    let claims = doc["claims"].as_array().cloned().unwrap_or_default();
    if let Some(chosen) = chosen_claim_id {
        if !claims.iter().any(|c| c["claimId"].as_str() == Some(chosen)) {
            return Err(not_found("chosenClaimId not found in dispute"));
        }
    }
    let objective_claims: Vec<&Value> = claims
        .iter()
        .filter(|claim| claim_has_objective_evidence(claim))
        .collect();
    match tier {
        "L1" => {
            // Two claims each backed by reproducible objective evidence are conflicting findings.
            // Conflicting evidence is escalated (and marked), never resolved by picking a side at L1.
            if objective_claims.len() > 1 {
                return Err(conflict(
                    "contradictory reproducible objective claims; escalate beyond L1",
                ));
            }
            let Some(chosen) = chosen_claim_id else {
                return Err(conflict(
                    "L1 decision must cite the evidence-backed chosenClaimId",
                ));
            };
            let claim = claims
                .iter()
                .find(|c| c["claimId"].as_str() == Some(chosen))
                .ok_or_else(|| not_found("chosenClaimId not found in dispute"))?;
            if !claim_has_objective_evidence(claim) {
                return Err(conflict(
                    "L1 requires reproducible objective evidence supporting the chosen claim",
                ));
            }
        }
        "L2" => {
            if doc["negotiations"]
                .as_array()
                .map(|a| a.is_empty())
                .unwrap_or(true)
            {
                return Err(conflict(
                    "L2 decision requires at least one negotiation round",
                ));
            }
        }
        "L3" => {
            if doc["negotiations"]
                .as_array()
                .map(|a| a.is_empty())
                .unwrap_or(true)
            {
                return Err(conflict(
                    "L3 coordinator decision requires an attempted negotiation round",
                ));
            }
            // L3 belongs to the common ancestor's Coordinator, not to a party, a child team's own
            // coordinator, or an unnamed caller.
            let coordinators = anchor_coordinator_ids(tx, &anchor)?;
            if !coordinators.iter().any(|id| id == decided_by) {
                return Err(conflict(format!(
                    "L3 decision must be issued by the coordinator of the anchor swarm {anchor}"
                )));
            }
            if !objective_claims.is_empty() {
                let chosen = chosen_claim_id.ok_or_else(|| {
                    conflict("objective evidence exists; cite the evidence-backed chosenClaimId")
                })?;
                let backed = objective_claims
                    .iter()
                    .any(|c| c["claimId"].as_str() == Some(chosen));
                if !backed {
                    return Err(conflict(
                        "decision cannot override reproducible objective evidence",
                    ));
                }
            }
        }
        "L4" => {
            let reviewer = opt_str(object, "independentReviewerMemberId").unwrap_or(decided_by);
            // The reviewer may come from any team inside the anchor subtree, but must be outside
            // the dispute entirely: not a party (in any team), not the author of the chosen claim,
            // and not someone who implemented one of the disputed tasks.
            validate_member_in_subtree(tx, &anchor, reviewer)?;
            if dispute_party_member_ids(&doc)
                .iter()
                .any(|party| party == reviewer)
            {
                return Err(conflict("independent reviewer cannot be a disputing party"));
            }
            let dispute_tasks: Vec<String> = doc["taskIds"]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .filter_map(|task| task.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if dispute_task_implementers(tx, &dispute_tasks)?
                .iter()
                .any(|member| member == reviewer)
            {
                return Err(conflict(
                    "independent reviewer cannot have implemented a disputed task",
                ));
            }
            if let Some(chosen) = chosen_claim_id {
                let claim = claims
                    .iter()
                    .find(|c| c["claimId"].as_str() == Some(chosen))
                    .ok_or_else(|| not_found("chosenClaimId not found in dispute"))?;
                if claim["authorMemberId"].as_str() == Some(reviewer) {
                    return Err(conflict(
                        "independent reviewer cannot be the author of the chosen claim",
                    ));
                }
            }
            if !objective_claims.is_empty() {
                let chosen = chosen_claim_id.ok_or_else(|| {
                    conflict("objective evidence exists; cite the evidence-backed chosenClaimId")
                })?;
                let backed = objective_claims
                    .iter()
                    .any(|c| c["claimId"].as_str() == Some(chosen));
                if !backed {
                    return Err(conflict(
                        "decision cannot override reproducible objective evidence",
                    ));
                }
            }
        }
        _ => {}
    }
    let decision_record = json!({
        "tier": tier,
        "decision": decision,
        "chosenClaimId": chosen_claim_id,
        "decidedBy": decided_by,
        "independentReviewerMemberId": if tier == "L4" {
            opt_str(object, "independentReviewerMemberId")
                .map(|s| Value::String(s.to_string()))
                .unwrap_or_else(|| json!(decided_by))
        } else {
            Value::Null
        },
        "reason": reason,
        "evidenceVersion": doc["evidenceVersion"],
        "atMs": now_ms,
    });
    doc["decisions"]
        .as_array_mut()
        .ok_or_else(|| internal("bad decisions"))?
        .push(decision_record.clone());
    let blocked = doc["blockedTasks"].as_array().cloned().unwrap_or_default();
    let mut events = Vec::new();
    let (restored, restored_swarms) =
        restore_tasks_for_dispute(tx, &swarm_id, dispute_id, &blocked, now_ms, &mut events)?;
    doc["status"] = json!("resolved");
    doc["tier"] = json!(tier);
    doc["updatedAtMs"] = json!(now_ms);
    doc["restoredTasks"] = json!(restored);
    save_dispute(tx, dispute_id, &doc, "processed")?;
    for task_swarm in &restored_swarms {
        schedule_swarm(tx, task_swarm, now_ms, &mut events)?;
    }
    events.insert(
        0,
        NewEvent::new(
            "dispute.resolved",
            json!({
                "disputeId": dispute_id,
                "swarmId": swarm_id,
                "tier": tier,
                "decision": decision,
                "chosenClaimId": chosen_claim_id,
                "decidedBy": decided_by,
                "reason": reason,
                "evidenceVersion": doc["evidenceVersion"],
                "restoredTasks": restored,
            }),
        ),
    );
    Ok((
        json!({
            "disputeId": dispute_id,
            "status": "resolved",
            "tier": tier,
            "decision": decision,
            "chosenClaimId": chosen_claim_id,
            "decidedBy": decided_by,
            "evidenceVersion": doc["evidenceVersion"],
            "restoredTasks": restored,
        }),
        events,
    ))
}

fn policy_match<'a>(action_kind: &str, patterns: &'a [String]) -> Option<&'a str> {
    patterns
        .iter()
        .map(String::as_str)
        .find(|pattern| action_kind == *pattern || action_kind.starts_with(*pattern))
}

/// Per-Swarm external-action authorization. `None` keeps legacy unrestricted behavior;
/// `Some(list)` permits only matching action kinds (`[]` denies all external actions).
fn swarm_action_rule(
    tx: &Transaction<'_>,
    swarm_id: Option<&str>,
    action_kind: &str,
) -> Result<Option<String>, RpcError> {
    let Some(swarm_id) = swarm_id else {
        return Ok(None);
    };
    let raw: Option<Option<String>> = tx
        .query_row(
            "SELECT allowed_action_kinds_json FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let Some(Some(raw)) = raw else {
        return Ok(None);
    };
    let allowed: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
    if policy_match(action_kind, &allowed).is_none() {
        Ok(Some("swarm-scope".to_string()))
    } else {
        Ok(None)
    }
}

/// Validates the task lease context for a broker request. When a request names a task it must
/// carry an active, fenced lease owned by the requesting member; callers may also pass an explicit
/// `leaseId` + `fencingToken` pair for strict fencing checks.
pub(crate) fn validate_broker_lease(
    tx: &Transaction<'_>,
    params: &Value,
    swarm_id: &str,
    member_id: &str,
    task_id: Option<&str>,
    now_ms: i64,
) -> Result<(), RpcError> {
    let object = obj(params)?;
    let state: String = tx
        .query_row(
            "SELECT state FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if !matches!(state.as_str(), "running" | "created") || has_non_running_ancestor(tx, swarm_id)? {
        return Err(conflict(
            "broker request blocked because swarm or ancestor is not running",
        ));
    }
    if let Some(lease_id) = opt_str(object, "leaseId") {
        let fencing_token = object
            .get("fencingToken")
            .and_then(Value::as_i64)
            .ok_or_else(|| invalid("fencingToken must be an integer"))?;
        let lease = validate_lease(tx, lease_id, fencing_token, now_ms)?;
        if lease.member_id != member_id {
            return Err(RpcError::new(
                ErrorCode::Forbidden,
                "member does not own this lease",
            ));
        }
        if lease.swarm_id != swarm_id {
            return Err(conflict("lease belongs to a different swarm"));
        }
        if let Some(task_id) = task_id {
            if lease.task_id != task_id {
                return Err(conflict("lease belongs to a different task"));
            }
        }
        return Ok(());
    }
    let Some(task_id) = task_id else {
        return Ok(());
    };
    let active: Option<(String, i64)> = tx
        .query_row(
            "SELECT lease_id,fencing_token FROM task_leases \
             WHERE task_id=?1 AND member_id=?2 AND status='active' \
             ORDER BY fencing_token DESC LIMIT 1",
            params![task_id, member_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((lease_id, fencing_token)) = active else {
        return Err(conflict(
            "member does not hold an active lease for this task",
        ));
    };
    let lease = validate_lease(tx, &lease_id, fencing_token, now_ms)?;
    if lease.member_id != member_id {
        return Err(conflict(
            "member does not hold an active lease for this task",
        ));
    }
    if lease.swarm_id != swarm_id {
        return Err(conflict("lease belongs to a different swarm"));
    }
    Ok(())
}

pub(crate) fn begin_action(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
    policy: &RiskPolicy,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let actor = req_str(object, "actor")?;
    let action_kind = req_str(object, "actionKind")?;
    let risk = match opt_str(object, "risk").unwrap_or("read_only") {
        "read_only" => "read_only",
        "idempotent_write" => "idempotent_write",
        "compensable" => "compensable",
        "irreversible" => "irreversible",
        "high_risk" => "high_risk",
        other => return Err(invalid(format!("unknown risk {other:?}"))),
    };
    let swarm_id = opt_str(object, "swarmId");
    if let Some(swarm_id) = swarm_id {
        if !swarm_exists(tx, swarm_id)? {
            return Err(not_found("swarm not found"));
        }
    }
    let idempotency = opt_str(object, "idempotencyKey");
    if let Some(key) = idempotency {
        let existing: Option<(
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            String,
            Option<String>,
        )> = tx
            .query_row(
                "SELECT l.id,l.state,l.authorization,l.approval_id,l.result_json,l.action_kind,a.status \
                 FROM action_ledger l LEFT JOIN approvals a ON a.id=l.approval_id \
                 WHERE l.idempotency_key=?1",
                params![key],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()
            .map_err(internal)?;
        if let Some((
            existing_id,
            state,
            authorization,
            approval_id,
            result_json,
            existing_kind,
            approval_status,
        )) = existing
        {
            if matches!(action_kind, "broker.http" | "model.request")
                || matches!(existing_kind.as_str(), "broker.http" | "model.request")
            {
                let matches: bool = tx
                    .query_row(
                        "SELECT action_kind=?2 AND actor=?3 AND swarm_id IS ?4 AND task_id IS ?5 \
                     AND risk=?6 AND target_service IS ?7 AND params_digest IS ?8 \
                     FROM action_ledger WHERE id=?1",
                        params![
                            existing_id,
                            action_kind,
                            actor,
                            swarm_id,
                            opt_str(object, "taskId"),
                            risk,
                            opt_str(object, "targetService"),
                            opt_str(object, "paramsDigest")
                        ],
                        |r| r.get(0),
                    )
                    .map_err(internal)?;
                if !matches {
                    return Err(conflict(
                        "idempotency key belongs to another request or scope",
                    ));
                }
                let swarm_denied = state == "intended"
                    && swarm_action_rule(tx, swarm_id, action_kind)?.is_some();
                if state == "intended"
                    && (policy_match(action_kind, &policy.forbidden_kinds).is_some()
                        || (approval_id.is_none()
                            && policy_match(action_kind, &policy.require_approval_kinds).is_some())
                        || swarm_denied)
                {
                    return Err(conflict("current policy no longer authorizes this intent"));
                }
            }
            return Ok((
                json!({
                    "actionId": existing_id,
                    "state": state,
                    "duplicate": true,
                    "requiresApproval": approval_id.is_some(),
                    "approvalId": approval_id,
                    "approvalStatus": approval_status,
                    "authorization": authorization,
                    "actionKind": action_kind,
                    "result": parse_json(&result_json),
                }),
                Vec::new(),
            ));
        }
    }
    if let Some(rule) = policy_match(action_kind, &policy.forbidden_kinds) {
        let id = format!("a-{}", uuid_v4());
        tx.execute(
            "INSERT INTO action_ledger(id,swarm_id,task_id,actor,action_kind,risk,idempotency_key,target_service,\
             params_digest,state,authorization,approval_id,created_at_ms,updated_at_ms) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'denied',?10,NULL,?11,?11)",
            params![
                id,
                swarm_id,
                opt_str(object, "taskId"),
                actor,
                action_kind,
                risk,
                idempotency,
                opt_str(object, "targetService"),
                opt_str(object, "paramsDigest"),
                format!("forbidden:{rule}"),
                now_ms
            ],
        )
        .map_err(tx_err)?;
        let event = NewEvent::new(
            "action.denied",
            json!({
                "actionId": id,
                "swarmId": swarm_id,
                "actor": actor,
                "actionKind": action_kind,
                "risk": risk,
                "rule": rule,
                "reason": "forbidden by local risk policy",
            }),
        );
        return Ok((
            json!({
                "actionId": id,
                "state": "denied",
                "requiresApproval": false,
                "approvalId": Value::Null,
                "denied": true,
                "policyRule": rule
            }),
            vec![event],
        ));
    }
    if let Some(rule) = swarm_action_rule(tx, swarm_id, action_kind)? {
        let id = format!("a-{}", uuid_v4());
        tx.execute(
            "INSERT INTO action_ledger(id,swarm_id,task_id,actor,action_kind,risk,idempotency_key,target_service,\
             params_digest,state,authorization,approval_id,created_at_ms,updated_at_ms) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'denied',?10,NULL,?11,?11)",
            params![
                id,
                swarm_id,
                opt_str(object, "taskId"),
                actor,
                action_kind,
                risk,
                idempotency,
                opt_str(object, "targetService"),
                opt_str(object, "paramsDigest"),
                format!("forbidden:{rule}"),
                now_ms
            ],
        )
        .map_err(tx_err)?;
        let event = NewEvent::new(
            "action.denied",
            json!({
                "actionId": id,
                "swarmId": swarm_id,
                "actor": actor,
                "actionKind": action_kind,
                "risk": risk,
                "rule": rule,
                "reason": "actionKind is not authorized for this swarm",
            }),
        );
        return Ok((
            json!({
                "actionId": id,
                "state": "denied",
                "requiresApproval": false,
                "approvalId": Value::Null,
                "denied": true,
                "policyRule": rule
            }),
            vec![event],
        ));
    }
    let policy_approval = policy_match(action_kind, &policy.require_approval_kinds);
    let requires_approval =
        matches!(risk, "irreversible" | "high_risk") || policy_approval.is_some();
    let compensation_for = opt_str(object, "compensationFor");
    if let Some(target_id) = compensation_for {
        let target: Option<(Option<String>, String)> = tx
            .query_row(
                "SELECT swarm_id,state FROM action_ledger WHERE id=?1",
                params![target_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(internal)?;
        let Some((target_swarm, _target_state)) = target else {
            return Err(not_found("compensation target action not found"));
        };
        if target_swarm.as_deref() != swarm_id {
            return Err(conflict("compensation target belongs to another swarm"));
        }
    }
    let id = format!("a-{}", uuid_v4());
    let state = "intended";
    let denied = false;
    let approval_id = if requires_approval {
        Some(format!("ap-{}", uuid_v4()))
    } else {
        None
    };
    tx.execute(
        "INSERT INTO action_ledger(id,swarm_id,task_id,actor,action_kind,risk,idempotency_key,target_service,\
         params_digest,state,authorization,approval_id,compensation_for,created_at_ms,updated_at_ms) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?14)",
        params![
            id,
            swarm_id,
            opt_str(object, "taskId"),
            actor,
            action_kind,
            risk,
            idempotency,
            opt_str(object, "targetService"),
            opt_str(object, "paramsDigest"),
            state,
            if requires_approval { "requires_approval" } else { "authorized" },
            approval_id,
            compensation_for,
            now_ms
        ],
    )
    .map_err(tx_err)?;
    if let Some(approval_id) = &approval_id {
        tx.execute(
            "INSERT INTO approvals(id,swarm_id,task_id,kind,requested_by,subject_json,status,created_at_ms) \
             VALUES(?1,?2,?3,?4,?5,?6,'pending',?7)",
            params![
                approval_id,
                swarm_id,
                opt_str(object, "taskId"),
                format!("action:{risk}"),
                actor,
                json!({
                    "actionId": id,
                    "actionKind": action_kind,
                    "risk": risk,
                    "targetService": opt_str(object, "targetService"),
                    "paramsDigest": opt_str(object, "paramsDigest"),
                })
                .to_string(),
                now_ms
            ],
        )
        .map_err(tx_err)?;
    }
    let events = vec![NewEvent::new(
        "action.intended",
        json!({
            "actionId": id,
            "swarmId": swarm_id,
            "taskId": opt_str(object, "taskId"),
            "actor": actor,
            "actionKind": action_kind,
            "risk": risk,
            "targetService": opt_str(object, "targetService"),
            "paramsDigest": opt_str(object, "paramsDigest"),
            "requiresApproval": requires_approval,
            "approvalId": approval_id,
            "state": state,
            "policyRule": policy_approval,
        }),
    )];
    Ok((
        json!({
            "actionId": id,
            "state": state,
            "requiresApproval": requires_approval,
            "approvalId": approval_id,
            "denied": denied,
            "policyRule": policy_approval,
            "compensationFor": compensation_for
        }),
        events,
    ))
}

fn update_action(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let action_id = req_str(object, "actionId")?;
    let state = req_str(object, "state")?;
    if !matches!(
        state,
        "dispatched" | "succeeded" | "failed" | "unknown" | "compensated" | "denied"
    ) {
        return Err(invalid("invalid action state transition"));
    }
    let existing: Option<(String, String, Option<String>)> = tx
        .query_row(
            "SELECT state,actor,swarm_id FROM action_ledger WHERE id=?1",
            params![action_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((old_state, _actor, swarm_id)) = existing else {
        return Err(not_found("action not found"));
    };
    let allowed_transition = old_state == state
        || matches!(
            (old_state.as_str(), state),
            ("intended", "dispatched")
                | ("intended", "unknown")
                | ("intended", "denied")
                | ("dispatched", "succeeded")
                | ("dispatched", "failed")
                | ("dispatched", "unknown")
                | ("dispatched", "compensated")
                | ("unknown", "succeeded")
                | ("unknown", "failed")
                | ("unknown", "compensated")
                | ("succeeded", "compensated")
        );
    if !allowed_transition {
        return Err(conflict(format!(
            "invalid action transition {old_state} -> {state}"
        )));
    }
    let approval_status: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT l.approval_id, a.status FROM action_ledger l \
             LEFT JOIN approvals a ON a.id = l.approval_id WHERE l.id=?1",
            params![action_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    if let Some((Some(_approval_id), approval_status)) = approval_status {
        match approval_status.as_deref() {
            Some("approved") => {}
            Some("denied") => return Err(conflict("action approval was denied")),
            _ => {
                if matches!(state, "dispatched" | "succeeded" | "failed" | "compensated") {
                    return Err(conflict("action requires an approved approval"));
                }
            }
        }
    }
    let result = object.get("result").cloned().unwrap_or_else(|| json!({}));
    let evidence = object
        .get("externalEvidence")
        .cloned()
        .unwrap_or_else(|| json!({}));
    tx.execute(
        "UPDATE action_ledger SET state=?1, result_json=?2, external_evidence_json=?3, \
         updated_at_ms=?4, authorization=COALESCE(?5,authorization) WHERE id=?6",
        params![
            state,
            result.to_string(),
            evidence.to_string(),
            now_ms,
            opt_str(object, "authorization"),
            action_id
        ],
    )
    .map_err(tx_err)?;
    let events = vec![NewEvent::new(
        "action.updated",
        json!({
            "actionId": action_id,
            "swarmId": swarm_id,
            "beforeState": old_state,
            "state": state,
            "evidence": evidence,
        }),
    )];
    Ok((json!({ "actionId": action_id, "state": state }), events))
}

fn create_handoff(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let task_id = req_str(object, "taskId")?;
    let from_member = opt_str(object, "fromMemberId");
    let to_member = req_str(object, "toMemberId")?;
    let raw_package = object.get("package").cloned().unwrap_or_else(|| json!({}));
    let mut package = raw_package
        .as_object()
        .cloned()
        .ok_or_else(|| invalid("handoff package must be an object"))?;
    let task_row: Option<(
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        Option<i64>,
        String,
        Option<String>,
        Option<String>,
    )> = tx
        .query_row(
            "SELECT swarm_id,title,description,status,risk,acceptance_json,attempt,max_attempts,\
             required_capabilities_json,branch,worktree_path FROM tasks WHERE id=?1",
            params![task_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                ))
            },
        )
        .optional()
        .map_err(internal)?;
    let Some((
        swarm_id,
        task_title,
        task_description,
        task_status,
        task_risk,
        task_acceptance_json,
        task_attempt,
        task_max_attempts,
        task_required_caps_json,
        task_branch,
        task_worktree,
    )) = task_row
    else {
        return Err(not_found("task not found"));
    };
    if let Some(from_member) = from_member {
        let from_ok: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM swarm_members WHERE id=?1 AND swarm_id=?2",
                params![from_member, swarm_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if from_ok == 0 {
            return Err(not_found("sender member not found in swarm"));
        }
    }
    let to_ok: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM swarm_members WHERE id=?1 AND swarm_id=?2",
            params![to_member, swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if to_ok == 0 {
        return Err(not_found("recipient member not found in swarm"));
    }
    let version: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(version),0)+1 FROM handoff_packages WHERE task_id=?1",
            params![task_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    // Structured snapshot fields are generated by Runtime and cannot be replaced by caller text.
    let swarm_acceptance_raw: String = tx
        .query_row(
            "SELECT acceptance_json FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let swarm_acceptance: Vec<Value> =
        serde_json::from_str(&swarm_acceptance_raw).unwrap_or_default();
    let linked_criteria: Vec<Value> = swarm_acceptance
        .into_iter()
        .filter(|criterion| criterion.get("taskId").and_then(Value::as_str) == Some(task_id))
        .collect();
    let acceptance_states = list_rows(
        tx,
        "SELECT criterion_id,status,evidence_json,updated_by,updated_at_ms \
         FROM acceptance_states WHERE swarm_id=?1 ORDER BY criterion_id",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "criterionId": r.get::<_, String>(0)?,
                "status": r.get::<_, String>(1)?,
                "evidence": parse_json(&r.get::<_, String>(2)?),
                "updatedBy": r.get::<_, Option<String>>(3)?,
                "updatedAtMs": r.get::<_, i64>(4)?,
            }))
        },
    )?;
    let deliverables = list_rows(
        tx,
        "SELECT id,member_id,kind,digest,ref_uri,summary,evidence_json,created_at_ms \
         FROM deliverables WHERE task_id=?1 ORDER BY created_at_ms, id",
        &[&task_id],
        |r| {
            Ok(json!({
                "deliverableId": r.get::<_, String>(0)?,
                "memberId": r.get::<_, Option<String>>(1)?,
                "kind": r.get::<_, String>(2)?,
                "digest": r.get::<_, Option<String>>(3)?,
                "refUri": r.get::<_, Option<String>>(4)?,
                "summary": r.get::<_, String>(5)?,
                "evidence": parse_json(&r.get::<_, String>(6)?),
                "createdAtMs": r.get::<_, i64>(7)?,
            }))
        },
    )?;
    let attempts = list_rows(
        tx,
        "SELECT attempt,member_id,reason,model,result,evidence_json,started_at_ms,ended_at_ms \
         FROM task_attempts WHERE task_id=?1 ORDER BY attempt ASC",
        &[&task_id],
        |r| {
            Ok(json!({
                "attempt": r.get::<_, i64>(0)?,
                "memberId": r.get::<_, Option<String>>(1)?,
                "reason": r.get::<_, Option<String>>(2)?,
                "model": r.get::<_, Option<String>>(3)?,
                "result": r.get::<_, Option<String>>(4)?,
                "evidence": parse_json(&r.get::<_, String>(5)?),
                "startedAtMs": r.get::<_, i64>(6)?,
                "endedAtMs": r.get::<_, Option<i64>>(7)?,
            }))
        },
    )?;
    let integration: Option<(String, Option<String>, i64, i64)> = tx
        .query_row(
            "SELECT status,detail,created_at_ms,updated_at_ms FROM integration_queue \
             WHERE task_id=?1 ORDER BY id DESC LIMIT 1",
            params![task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(internal)?;
    let target_scope: Option<(String, String, Option<i64>)> = tx
        .query_row(
            "SELECT m.role,m.capabilities_json,s.team_profile_version \
             FROM swarm_members m JOIN swarms s ON s.id=m.swarm_id \
             WHERE m.id=?1 AND m.swarm_id=?2",
            params![to_member, swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(internal)?;
    let (target_role, target_caps_json, team_profile_version) =
        target_scope.unwrap_or_else(|| ("".into(), "[]".into(), None));
    package.insert(
        "task".into(),
        json!({
            "taskId": task_id,
            "title": task_title,
            "description": task_description,
            "status": task_status,
            "risk": task_risk,
            "attempt": task_attempt,
            "maxAttempts": task_max_attempts,
            "requiredCapabilities": parse_json(&task_required_caps_json),
            "acceptance": parse_json(&task_acceptance_json),
            "branch": task_branch,
            "worktreePath": task_worktree,
        }),
    );
    package.insert(
        "acceptance".into(),
        json!({
            "linkedSwarmCriteria": linked_criteria,
            "states": acceptance_states,
        }),
    );
    package.insert("deliverables".into(), json!(deliverables));
    package.insert("attempts".into(), json!(attempts));
    package.insert(
        "validation".into(),
        json!({
            "reviewPassed": tx
                .query_row(
                    "SELECT review_passed FROM tasks WHERE id=?1",
                    params![task_id],
                    |r| r.get::<_, i64>(0),
                )
                .optional()
                .map_err(internal)?
                .map(|v| v != 0)
                .unwrap_or(false),
            "reviewedBy": tx
                .query_row(
                    "SELECT reviewed_by FROM tasks WHERE id=?1",
                    params![task_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()
                .map_err(internal)?
                .flatten(),
            "latestIntegration": integration.map(|(status, detail, created, updated)| json!({
                "status": status,
                "detail": detail,
                "createdAtMs": created,
                "updatedAtMs": updated,
            })),
        }),
    );
    package.insert(
        "authorizationScopeReference".into(),
        json!({
            "memberId": to_member,
            "role": target_role,
            "capabilities": parse_json(&target_caps_json),
            "teamProfileVersion": team_profile_version,
            "note": "reference only; grants are re-validated against current policy and never expanded by a handoff",
        }),
    );
    package.insert(
        "handoff".into(),
        json!({
            "version": version,
            "fromMemberId": from_member,
            "toMemberId": to_member,
            "createdAtMs": now_ms,
        }),
    );
    let id = format!("h-{}", uuid_v4());
    tx.execute(
        "INSERT INTO handoff_packages(id,task_id,swarm_id,version,from_member_id,to_member_id,package_json,created_at_ms) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![id, task_id, swarm_id, version, from_member, to_member, Value::Object(package).to_string(), now_ms],
    )
    .map_err(tx_err)?;
    let events = vec![NewEvent::new(
        "handoff.created",
        json!({
            "handoffId": id,
            "swarmId": swarm_id,
            "taskId": task_id,
            "version": version,
            "fromMemberId": from_member,
            "toMemberId": to_member,
        }),
    )];
    Ok((json!({ "handoffId": id, "version": version }), events))
}

fn acknowledge_handoff(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let handoff_id = req_str(object, "handoffId")?;
    let member_id = req_str(object, "memberId")?;
    let row: Option<(String, String, String, Option<i64>)> = tx
        .query_row(
            "SELECT task_id,swarm_id,to_member_id,acknowledged_at_ms FROM handoff_packages WHERE id=?1",
            params![handoff_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((task_id, swarm_id, to_member, ack)) = row else {
        return Err(not_found("handoff not found"));
    };
    if to_member != member_id {
        return Err(conflict(
            "only the designated recipient may acknowledge a handoff",
        ));
    }
    if ack.is_some() {
        return Err(conflict("handoff already acknowledged"));
    }
    let latest_version: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(version),0) FROM handoff_packages WHERE task_id=?1",
            params![task_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let this_version: i64 = tx
        .query_row(
            "SELECT version FROM handoff_packages WHERE id=?1",
            params![handoff_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if this_version < latest_version {
        return Err(conflict(format!(
            "newer handoff version {latest_version} exists; acknowledge the latest package"
        )));
    }
    tx.execute(
        "UPDATE handoff_packages SET acknowledged_at_ms=?1 WHERE id=?2",
        params![now_ms, handoff_id],
    )
    .map_err(tx_err)?;
    let events = vec![NewEvent::new(
        "handoff.acknowledged",
        json!({ "handoffId": handoff_id, "swarmId": swarm_id, "taskId": task_id, "memberId": member_id }),
    )];
    Ok((
        json!({ "handoffId": handoff_id, "acknowledged": true }),
        events,
    ))
}

fn request_approval(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let kind = req_str(object, "kind")?;
    let swarm_id = opt_str(object, "swarmId");
    if let Some(swarm_id) = swarm_id {
        if !swarm_exists(tx, swarm_id)? {
            return Err(not_found("swarm not found"));
        }
    }
    let mut subject = object.get("subject").cloned().unwrap_or_else(|| json!({}));
    let requested_by = opt_str(object, "requestedBy").unwrap_or("user");
    let grant_type: String = opt_str(object, "grantType")
        .or_else(|| subject["grantType"].as_str())
        .unwrap_or("one-time").to_string();
    if !matches!(grant_type.as_str(), "one-time" | "standing") {
        return Err(invalid("grantType must be \"one-time\" or \"standing\""));
    }
    let scope: String = opt_str(object, "scope")
        .or_else(|| subject["scope"].as_str())
        .or_else(|| subject["url"].as_str())
        .or_else(|| subject["target"].as_str())
        .unwrap_or(kind).to_string();
    let why: String = opt_str(object, "reason")
        .or_else(|| subject["reason"].as_str())
        .unwrap_or("not specified by requester").to_string();
    let impact: String = opt_str(object, "impact")
        .or_else(|| subject["impact"].as_str())
        .unwrap_or("仅限 subject 中描述的单次动作；不自动授予其他主机、文件或成员权限").to_string();
    let brief = json!({
        "scope": scope,
        "why": why,
        "impact": impact,
        "grantType": grant_type,
        "authorityNote": "此为审批说明与审计标签，不替代 Runtime 的成员 grant、Secret Broker allowedHosts 与沙箱校验。",
    });
    if let Some(map) = subject.as_object_mut() {
        map.insert("decisionBrief".into(), brief.clone());
        map.insert("grantType".into(), json!(grant_type));
    }
    let id = format!("ap-{}", uuid_v4());
    tx.execute(
        "INSERT INTO approvals(id,swarm_id,task_id,kind,requested_by,subject_json,status,created_at_ms) \
         VALUES(?1,?2,?3,?4,?5,?6,'pending',?7)",
        params![
            id,
            swarm_id,
            opt_str(object, "taskId"),
            kind,
            requested_by,
            subject.to_string(),
            now_ms
        ],
    )
    .map_err(tx_err)?;
    let events = vec![NewEvent::new(
        "approval.requested",
        json!({
            "approvalId": id,
            "swarmId": swarm_id,
            "taskId": opt_str(object, "taskId"),
            "kind": kind,
            "requestedBy": requested_by,
            "subject": subject,
        }),
    )];
    Ok((json!({ "approvalId": id, "status": "pending" }), events))
}

fn decide_approval(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let approval_id = req_str(object, "approvalId")?;
    let approved = object
        .get("approved")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid("approved must be a boolean"))?;
    let decided_by = req_str(object, "decidedBy")?;
    let reason = opt_str(object, "reason").unwrap_or("");
    let row: Option<(Option<String>, Option<String>, String, String)> = tx
        .query_row(
            "SELECT swarm_id,task_id,status,subject_json FROM approvals WHERE id=?1",
            params![approval_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((swarm_id, task_id, status, subject_json)) = row else {
        return Err(not_found("approval not found"));
    };
    let subject: Value = serde_json::from_str(&subject_json).unwrap_or(Value::Null);
    let decision_brief = subject["decisionBrief"].clone();
    let grant_type = subject["grantType"].as_str().unwrap_or("one-time").to_string();
    if status != "pending" {
        return Err(conflict(format!("approval is already {status}")));
    }
    let new_status = if approved { "approved" } else { "denied" };
    tx.execute(
        "UPDATE approvals SET status=?1, decided_by=?2, reason=?3, decided_at_ms=?4 WHERE id=?5",
        params![new_status, decided_by, reason, now_ms, approval_id],
    )
    .map_err(tx_err)?;
    // Denying a high-risk action also denies the linked Action Ledger entry.
    let linked_action: Option<String> = tx
        .query_row(
            "SELECT id FROM action_ledger WHERE approval_id=?1",
            params![approval_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(internal)?;
    if let Some(action_id) = linked_action {
        if approved {
            tx.execute(
                "UPDATE action_ledger SET authorization='approved', updated_at_ms=?1 WHERE id=?2",
                params![now_ms, action_id],
            )
            .map_err(tx_err)?;
        } else {
            tx.execute(
                "UPDATE action_ledger SET state='denied', authorization='denied', updated_at_ms=?1 WHERE id=?2",
                params![now_ms, action_id],
            )
            .map_err(tx_err)?;
        }
    }
    let events = vec![NewEvent::new(
        "approval.decided",
        json!({
            "approvalId": approval_id,
            "swarmId": swarm_id,
            "taskId": task_id,
            "approved": approved,
            "decidedBy": decided_by,
            "reason": reason,
            "grantType": grant_type,
            "decisionBrief": decision_brief,
        }),
    )];
    Ok((
        json!({"approvalId": approval_id, "status": new_status, "grantType": grant_type}),
        events,
    ))
}

/// User-configured soft cost reminders. Never pauses or enforces a cap.
pub(crate) fn cost_alert_events(
    tx: &Transaction<'_>,
    swarm_id: &str,
    old_spent: f64,
    new_spent: f64,
    budget: f64,
    _now_ms: i64,
) -> Vec<NewEvent> {
    if new_spent <= old_spent || !new_spent.is_finite() {
        return Vec::new();
    }
    let raw: Option<String> = tx.query_row(
        "SELECT value FROM runtime_meta WHERE key=?1",
        params![format!("cost_alert:{swarm_id}")], |r| r.get(0),
    ).optional().map_err(internal).unwrap_or(None);
    let Some(alert) = raw.and_then(|v| serde_json::from_str::<Value>(&v).ok())
        .and_then(|v| v["alertCny"].as_f64()).filter(|v| *v > 0.0) else { return Vec::new() };
    let before_level = (old_spent / alert + 1e-9).floor() as i64;
    let after_level = (new_spent / alert + 1e-9).floor() as i64;
    if after_level <= before_level { return Vec::new(); }
    vec![NewEvent::new("cost.alert", json!({
        "swarmId": swarm_id,
        "alertCny": alert,
        "thresholdLevel": after_level,
        "thresholdCny": alert * after_level as f64,
        "spentCny": new_spent,
        "budgetCny": budget,
        "budgetUnlimited": budget <= 0.0,
        "budgetUsedFraction": if budget > 0.0 { Some(new_spent / budget) } else { None },
        "softReminder": true,
        "paused": false,
        "message": format!("费用增长提醒：累计 ¥{new_spent:.2}，已越过第 {after_level} 个 ¥{alert:.2} 软提醒阈值；仅提醒，不限制继续执行。"),
    }))]
}

fn set_cost_alert(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let alert = opt_f64(object, "alertCny", -1.0)?;
    if !alert.is_finite() || alert < 0.0 {
        return Err(invalid("alertCny must be a finite non-negative number"));
    }
    swarm_state(tx, &swarm_id)?;
    tx.execute(
        "INSERT INTO runtime_meta(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![format!("cost_alert:{swarm_id}"), json!({"alertCny":alert,"updatedAtMs":now_ms}).to_string()],
    ).map_err(tx_err)?;
    Ok((json!({"swarmId":swarm_id,"alertCny":alert,"hardCap":false,"updatedAtMs":now_ms}),
        vec![NewEvent::new("cost.alert_configured", json!({
            "swarmId":swarm_id,"alertCny":alert,"enabled":alert>0.0,"hardCap":false,
            "changedBy":opt_str(object,"changedBy").unwrap_or("user")
        }))]))
}

fn record_cost(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let amount = opt_f64(object, "amountCny", -1.0)?;
    if object.get("amountCny").is_none() || amount <= 0.0 {
        return Err(invalid("amountCny must be a positive number"));
    }
    let (state, budget, spent, _, _, _) = swarm_state(tx, swarm_id)?;
    if budget > 0.0 && spent + amount > budget + 1e-9 {
        return Err(conflict(format!(
            "cost {amount} would exceed swarm budget {budget} (spent {spent})"
        )));
    }
    let reserved: f64 = tx
        .query_row(
            "SELECT COALESCE(SUM(CASE WHEN d.budget_cny>c.spent_cny THEN d.budget_cny-c.spent_cny ELSE 0 END),0) \
             FROM delegations d JOIN swarms c ON c.id=d.child_swarm_id \
             WHERE d.parent_swarm_id=?1 AND d.status IN ('active','rework')",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if state != "running" && state != "created" {
        return Err(conflict(format!(
            "cost cannot be recorded while swarm is {state}"
        )));
    }
    if has_non_running_ancestor(tx, swarm_id)? {
        return Err(conflict(
            "cost cannot be recorded while a parent swarm is not running",
        ));
    }
    if let Some(reason) = delegation_block_reason(tx, swarm_id, now_ms)? {
        return Err(conflict(format!("cost cannot be recorded: {reason}")));
    }
    let overbudget_ancestor: Option<(String, f64, f64)> = tx
        .query_row(
            "WITH RECURSIVE anc(id) AS ( \
               SELECT parent_swarm_id FROM swarms WHERE id=?1 AND parent_swarm_id IS NOT NULL \
               UNION ALL \
               SELECT s.parent_swarm_id FROM swarms s JOIN anc a ON s.id=a.id \
               WHERE s.parent_swarm_id IS NOT NULL) \
             SELECT p.id,p.budget_cny,p.spent_cny FROM anc JOIN swarms p ON p.id=anc.id \
             WHERE p.budget_cny > 0.0 AND p.spent_cny + ?2 > p.budget_cny + 1e-9 \
             ORDER BY p.recursion_depth ASC, p.id ASC LIMIT 1",
            params![swarm_id, amount],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(internal)?;
    if let Some((ancestor_id, ancestor_budget, ancestor_spent)) = overbudget_ancestor {
        return Err(conflict(format!(
            "cost {amount} would exceed ancestor swarm {ancestor_id} budget {ancestor_budget} (spent {ancestor_spent})"
        )));
    }
    if budget > 0.0 && spent + reserved + amount > budget + 1e-9 {
        return Err(conflict(format!(
            "cost {amount} would exceed unreserved parent budget (spent {spent}, reserved {reserved}, budget {budget})"
        )));
    }
    let task_id = opt_str(object, "taskId");
    let mut task_budget_state: Option<(String, f64, f64)> = None;
    if let Some(task_id) = task_id {
        let row: Option<(String, f64, f64)> = tx
            .query_row(
                "SELECT swarm_id,budget_cny,spent_cny FROM tasks WHERE id=?1",
                params![task_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(internal)?;
        let Some((task_swarm, task_budget, task_spent)) = row else {
            return Err(not_found("task not found"));
        };
        if task_swarm != swarm_id {
            return Err(conflict("task does not belong to this swarm"));
        }
        if task_budget > 0.0 && task_spent + amount > task_budget + 1e-9 {
            return Err(conflict(format!(
                "cost {amount} would exceed task budget {task_budget} (spent {task_spent})"
            )));
        }
        task_budget_state = Some((task_id.to_string(), task_budget, task_spent + amount));
    }
    let member_id = opt_str(object, "memberId");
    if let Some(member_id) = member_id {
        let row: Option<(f64, f64)> = tx
            .query_row(
                "SELECT budget_cny,spent_cny FROM swarm_members WHERE id=?1 AND swarm_id=?2",
                params![member_id, swarm_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(internal)?;
        let Some((member_budget, member_spent)) = row else {
            return Err(not_found("member not found in swarm"));
        };
        if member_budget > 0.0 && member_spent + amount > member_budget + 1e-9 {
            return Err(conflict(format!(
                "cost {amount} would exceed member budget {member_budget} (spent {member_spent})"
            )));
        }
        tx.execute(
            "UPDATE swarm_members SET spent_cny=spent_cny+?1, updated_at_ms=?2 WHERE id=?3",
            params![amount, now_ms, member_id],
        )
        .map_err(tx_err)?;
    }
    tx.execute(
        "UPDATE swarms SET direct_spent_cny=direct_spent_cny+?1, \
         spent_cny=spent_cny+?1, updated_at_ms=?2 WHERE id=?3",
        params![amount, now_ms, swarm_id],
    )
    .map_err(tx_err)?;
    tx.execute(
        "WITH RECURSIVE ancestors(id) AS ( \
           SELECT parent_swarm_id FROM swarms WHERE id=?1 AND parent_swarm_id IS NOT NULL \
           UNION ALL \
           SELECT s.parent_swarm_id FROM swarms s JOIN ancestors a ON s.id=a.id \
           WHERE s.parent_swarm_id IS NOT NULL) \
         UPDATE swarms SET spent_cny=spent_cny+?2,updated_at_ms=?3 \
         WHERE id IN (SELECT id FROM ancestors)",
        params![swarm_id, amount, now_ms],
    )
    .map_err(tx_err)?;
    let mut task_paused_by_budget = false;
    if let Some((task_id, _, new_task_spent)) = &task_budget_state {
        tx.execute(
            "UPDATE tasks SET spent_cny=spent_cny+?1, updated_at_ms=?2 WHERE id=?3",
            params![amount, now_ms, task_id],
        )
        .map_err(tx_err)?;
        let task_status: String = tx
            .query_row(
                "SELECT status FROM tasks WHERE id=?1",
                params![task_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        let (task_budget, _) = {
            let (_, b, s) = task_budget_state.as_ref().unwrap();
            (*b, *s)
        };
        if task_budget > 0.0
            && *new_task_spent >= task_budget - 1e-9
            && matches!(
                task_status.as_str(),
                "assigned" | "in_progress" | "blocked" | "review"
            )
        {
            let holder: Option<String> = tx
                .query_row(
                    "SELECT member_id FROM task_leases WHERE task_id=?1 AND status='active'",
                    params![task_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(internal)?;
            tx.execute(
                "UPDATE task_leases SET status='revoked', ended_at_ms=?1 \
                 WHERE task_id=?2 AND status='active'",
                params![now_ms, task_id],
            )
            .map_err(tx_err)?;
            tx.execute(
                "UPDATE tasks SET status='paused', assignee_member_id=NULL, lease_id=NULL, \
                 updated_at_ms=?1 WHERE id=?2",
                params![now_ms, task_id],
            )
            .map_err(tx_err)?;
            if let Some(holder) = holder {
                tx.execute(
                    "UPDATE swarm_members SET status='idle', updated_at_ms=?1 \
                     WHERE id=?2 AND status='busy'",
                    params![now_ms, holder],
                )
                .map_err(tx_err)?;
            }
            task_paused_by_budget = true;
        }
    }
    tx.execute(
        "INSERT INTO resource_usage(swarm_id,member_id,task_id,kind,amount,unit,at_ms) \
         VALUES(?1,?2,?3,?4,?5,'CNY',?6)",
        params![
            swarm_id,
            member_id,
            opt_str(object, "taskId"),
            opt_str(object, "kind").unwrap_or("model"),
            amount,
            now_ms
        ],
    )
    .map_err(tx_err)?;
    let new_spent = spent + amount;
    let remaining = if budget > 0.0 {
        (budget - new_spent).max(0.0)
    } else {
        -1.0
    };
    let mut events = vec![NewEvent::new(
        "cost.recorded",
        json!({
            "swarmId": swarm_id,
            "memberId": member_id,
            "taskId": opt_str(object, "taskId"),
            "kind": opt_str(object, "kind").unwrap_or("model"),
            "amountCny": amount,
            "spentCny": new_spent,
            "budgetCny": budget,
        }),
    )];
    if budget > 0.0 && new_spent >= budget {
        events.push(NewEvent::new(
            "budget.exhausted",
            json!({ "swarmId": swarm_id, "spentCny": new_spent, "budgetCny": budget }),
        ));
    }
    if let Some((task_id, task_budget, new_task_spent)) = &task_budget_state {
        if *task_budget > 0.0 && *new_task_spent >= task_budget - 1e-9 {
            events.push(NewEvent::new(
                "task.budget_exhausted",
                json!({
                    "swarmId": swarm_id,
                    "taskId": task_id,
                    "spentCny": new_task_spent,
                    "budgetCny": task_budget,
                    "paused": task_paused_by_budget,
                }),
            ));
        }
    }
    events.extend(cost_alert_events(tx, &swarm_id, spent, new_spent, budget, now_ms));
    Ok((
        json!({
            "swarmId": swarm_id,
            "amountCny": amount,
            "spentCny": new_spent,
            "budgetCny": budget,
            "remainingCny": remaining,
            "taskId": task_id,
            "taskBudgetCny": task_budget_state.as_ref().map(|(_, b, _)| *b),
            "taskSpentCny": task_budget_state.as_ref().map(|(_, _, s)| *s),
        }),
        events,
    ))
}

fn list_approvals(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = opt_str(object, "swarmId");
    let sql = if swarm_id.is_some() {
        "SELECT id,swarm_id,task_id,kind,requested_by,subject_json,status,decided_by,reason,created_at_ms,decided_at_ms \
         FROM approvals WHERE swarm_id=?1 ORDER BY created_at_ms ASC, id ASC"
    } else {
        "SELECT id,swarm_id,task_id,kind,requested_by,subject_json,status,decided_by,reason,created_at_ms,decided_at_ms \
         FROM approvals ORDER BY created_at_ms ASC, id ASC"
    };
    let mapper = |r: &rusqlite::Row<'_>| {
        Ok(json!({
            "approvalId": r.get::<_, String>(0)?,
            "swarmId": r.get::<_, Option<String>>(1)?,
            "taskId": r.get::<_, Option<String>>(2)?,
            "kind": r.get::<_, String>(3)?,
            "requestedBy": r.get::<_, Option<String>>(4)?,
            "subject": parse_json(&r.get::<_, String>(5)?),
            "status": r.get::<_, String>(6)?,
            "decidedBy": r.get::<_, Option<String>>(7)?,
            "reason": r.get::<_, Option<String>>(8)?,
            "createdAtMs": r.get::<_, i64>(9)?,
            "decidedAtMs": r.get::<_, Option<i64>>(10)?,
        }))
    };
    let rows = if let Some(swarm_id) = swarm_id {
        list_rows(conn, sql, &[&swarm_id], mapper)?
    } else {
        list_rows(conn, sql, &[], mapper)?
    };
    Ok(json!({ "approvals": rows }))
}

fn delegation_json(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "delegationId": r.get::<_, String>(0)?,
        "parentSwarmId": r.get::<_, String>(1)?,
        "childSwarmId": r.get::<_, String>(2)?,
        "objective": r.get::<_, String>(3)?,
        "acceptance": parse_json(&r.get::<_, String>(4)?),
        "allowedCapabilities": parse_json(&r.get::<_, String>(5)?),
        "allowedDirs": parse_json(&r.get::<_, String>(6)?),
        "allowedTools": parse_json(&r.get::<_, String>(7)?),
        "budgetCny": r.get::<_, f64>(8)?,
        "deadlineAtMs": r.get::<_, Option<i64>>(9)?,
        "status": r.get::<_, String>(10)?,
        "decisionBy": r.get::<_, Option<String>>(11)?,
        "decisionReason": r.get::<_, Option<String>>(12)?,
        "summary": r.get::<_, Option<String>>(13)?,
        "createdAtMs": r.get::<_, i64>(14)?,
        "updatedAtMs": r.get::<_, i64>(15)?,
    }))
}

fn list_delegations(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = opt_str(object, "swarmId");
    let sql = if swarm_id.is_some() {
        "SELECT id,parent_swarm_id,child_swarm_id,objective,acceptance_json,\
         allowed_capabilities_json,allowed_dirs_json,allowed_tools_json,budget_cny,\
         deadline_at_ms,status,decision_by,decision_reason,summary,created_at_ms,updated_at_ms \
         FROM delegations WHERE parent_swarm_id=?1 OR child_swarm_id=?1 \
         ORDER BY created_at_ms ASC, id ASC"
    } else {
        "SELECT id,parent_swarm_id,child_swarm_id,objective,acceptance_json,\
         allowed_capabilities_json,allowed_dirs_json,allowed_tools_json,budget_cny,\
         deadline_at_ms,status,decision_by,decision_reason,summary,created_at_ms,updated_at_ms \
         FROM delegations ORDER BY created_at_ms ASC, id ASC"
    };
    let rows = if let Some(swarm_id) = swarm_id {
        list_rows(conn, sql, &[&swarm_id], delegation_json)?
    } else {
        list_rows(conn, sql, &[], delegation_json)?
    };
    Ok(json!({ "delegations": rows }))
}

fn delegation_lineage(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if exists == 0 {
        return Err(not_found("swarm not found"));
    }
    let mut lineage = Vec::new();
    let mut current = Some(swarm_id.to_string());
    let mut seen = Vec::new();
    // Walk upward; reverse later so the chain reads root -> requested swarm.
    while let Some(id) = current {
        if seen.contains(&id) {
            break;
        }
        seen.push(id.clone());
        let row: Option<(String, String, Option<String>, i64, f64, f64)> = conn
            .query_row(
                "SELECT goal,state,parent_swarm_id,recursion_depth,budget_cny,spent_cny \
                 FROM swarms WHERE id=?1",
                params![id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()
            .map_err(internal)?;
        let Some((goal, state, parent_opt, depth, budget, spent)) = row else {
            break;
        };
        let delegation_id: Option<String> = conn
            .query_row(
                "SELECT id FROM delegations WHERE child_swarm_id=?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        lineage.push(json!({
            "swarmId": id,
            "goal": goal,
            "state": state,
            "parentSwarmId": parent_opt.clone(),
            "recursionDepth": depth,
            "delegationId": delegation_id,
            "budgetCny": budget,
            "spentCny": spent,
        }));
        current = parent_opt;
    }
    lineage.reverse();
    let mut stmt = conn
        .prepare(
            "WITH RECURSIVE tree(id,depth) AS ( \
               SELECT id,1 FROM swarms WHERE parent_swarm_id=?1 \
               UNION ALL \
               SELECT s.id,t.depth+1 FROM swarms s JOIN tree t ON s.parent_swarm_id=t.id) \
             SELECT id,depth FROM tree ORDER BY depth ASC, id ASC",
        )
        .map_err(internal)?;
    let descendants = stmt
        .query_map(params![swarm_id], |r| {
            Ok(json!({
                "swarmId": r.get::<_, String>(0)?,
                "relativeDepth": r.get::<_, i64>(1)?,
            }))
        })
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    Ok(json!({
        "swarmId": swarm_id,
        "depth": lineage.len().saturating_sub(1),
        "lineage": lineage,
        "descendants": descendants,
    }))
}

fn decide_delegation(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let delegation_id = req_str(object, "delegationId")?;
    let decision = opt_str(object, "decision").unwrap_or("accept");
    if !matches!(decision, "accept" | "rework" | "reject" | "cancel") {
        return Err(invalid("decision must be accept, rework, reject or cancel"));
    }
    let row: Option<(String, String, String, String, String)> = tx
        .query_row(
            "SELECT parent_swarm_id,child_swarm_id,status,acceptance_json,objective \
             FROM delegations WHERE id=?1",
            params![delegation_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(internal)?;
    let Some((parent_id, child_id, status, acceptance_json, objective)) = row else {
        return Err(not_found("delegation not found"));
    };
    if matches!(
        status.as_str(),
        "returned" | "rejected" | "cancelled" | "expired"
    ) {
        return Err(conflict(format!("delegation is already {status}")));
    }
    let decided_by = match opt_str(object, "decidedByMemberId") {
        Some(member_id) => {
            let exists: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM swarm_members WHERE id=?1 AND swarm_id=?2",
                    params![member_id, parent_id],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if exists == 0 {
                return Err(conflict(
                    "decidedByMemberId must belong to the parent swarm",
                ));
            }
            member_id.to_string()
        }
        None => opt_str(object, "decidedBy").unwrap_or("user").to_string(),
    };
    let reason = opt_str(object, "reason").unwrap_or("").to_string();
    let summary = opt_str(object, "summary").unwrap_or("").to_string();
    let child_state: String = tx
        .query_row(
            "SELECT state FROM swarms WHERE id=?1",
            params![child_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let mut events = Vec::new();
    match decision {
        "accept" => {
            if child_state != "completed" {
                return Err(conflict(format!(
                    "cannot accept delegated swarm in state {child_state}; it must complete first"
                )));
            }
            tx.execute(
                "UPDATE delegations SET status='returned',decision_by=?1,decision_reason=?2,\
                 summary=?3,updated_at_ms=?4 WHERE id=?5",
                params![decided_by, reason, summary, now_ms, delegation_id],
            )
            .map_err(tx_err)?;
            events.push(NewEvent::new(
                "delegation.accepted",
                json!({
                    "delegationId": delegation_id,
                    "parentSwarmId": parent_id,
                    "childSwarmId": child_id,
                    "decidedBy": decided_by,
                    "reason": reason,
                    "summary": summary,
                }),
            ));
            check_swarm_completion(tx, &parent_id, now_ms, &mut events)?;
            Ok((
                json!({
                    "delegationId": delegation_id,
                    "parentSwarmId": parent_id,
                    "childSwarmId": child_id,
                    "status": "returned",
                }),
                events,
            ))
        }
        "reject" => {
            // Rejection is terminal for the delegated execution: revoke its leases and stop the
            // whole descendant subtree before releasing the unused reservation.
            let mut rejected_swarm_ids = vec![child_id.clone()];
            rejected_swarm_ids.extend(descendant_swarm_ids(tx, &child_id)?);
            let mut nested_delegations: Vec<(String, String, String)> = Vec::new();
            for id in &rejected_swarm_ids {
                let rows: Vec<(String, String, String)> = {
                    let mut stmt = tx
                        .prepare(
                            "SELECT id,parent_swarm_id,child_swarm_id FROM delegations \
                             WHERE parent_swarm_id=?1 AND status IN ('active','rework') \
                             ORDER BY created_at_ms ASC, id ASC",
                        )
                        .map_err(internal)?;
                    let rows = stmt
                        .query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                        .map_err(internal)?
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(internal)?;
                    rows
                };
                nested_delegations.extend(rows);
                tx.execute("UPDATE task_leases SET status='revoked',ended_at_ms=?1 WHERE swarm_id=?2 AND status='active'", params![now_ms, id]).map_err(tx_err)?;
                tx.execute("UPDATE tasks SET status='cancelled',lease_id=NULL,updated_at_ms=?1 WHERE swarm_id=?2 AND status NOT IN ('completed','cancelled')", params![now_ms, id]).map_err(tx_err)?;
                tx.execute("UPDATE swarm_members SET status='stopped',updated_at_ms=?1 WHERE swarm_id=?2 AND status != 'stopped'", params![now_ms, id]).map_err(tx_err)?;
                tx.execute("UPDATE swarms SET state='cancelled',updated_at_ms=?1 WHERE id=?2 AND state NOT IN ('completed','failed','cancelled')", params![now_ms, id]).map_err(tx_err)?;
            }
            tx.execute(
                "UPDATE delegations SET status='rejected',decision_by=?1,decision_reason=?2,\
                 summary=?3,updated_at_ms=?4 WHERE id=?5",
                params![decided_by, reason, summary, now_ms, delegation_id],
            )
            .map_err(tx_err)?;
            events.push(NewEvent::new(
                "delegation.rejected",
                json!({
                    "delegationId": delegation_id,
                    "parentSwarmId": parent_id,
                    "childSwarmId": child_id,
                    "decidedBy": decided_by,
                    "reason": reason,
                }),
            ));
            let nested_reason = if reason.trim().is_empty() {
                "parent delegation rejected".to_string()
            } else {
                format!("parent delegation rejected: {reason}")
            };
            for (nested_id, nested_parent, nested_child) in nested_delegations {
                tx.execute(
                    "UPDATE delegations SET status='rejected',decision_by=?1,decision_reason=?2,\
                     updated_at_ms=?3 WHERE id=?4",
                    params![&decided_by, &nested_reason, now_ms, &nested_id],
                )
                .map_err(tx_err)?;
                events.push(NewEvent::new(
                    "delegation.rejected",
                    json!({
                        "delegationId": nested_id,
                        "parentSwarmId": nested_parent,
                        "childSwarmId": nested_child,
                        "decidedBy": decided_by.clone(),
                        "reason": nested_reason.clone(),
                        "cascadedFrom": delegation_id,
                    }),
                ));
            }
            check_swarm_completion(tx, &parent_id, now_ms, &mut events)?;
            Ok((
                json!({
                    "delegationId": delegation_id,
                    "parentSwarmId": parent_id,
                    "childSwarmId": child_id,
                    "status": "rejected",
                }),
                events,
            ))
        }
        "cancel" => {
            tx.execute(
                "UPDATE delegations SET status='cancelled',decision_by=?1,decision_reason=?2,\
                 updated_at_ms=?3 WHERE id=?4",
                params![decided_by, reason, now_ms, delegation_id],
            )
            .map_err(tx_err)?;
            let mut cancelled = vec![child_id.clone()];
            cancelled.extend(descendant_swarm_ids(tx, &child_id)?);
            for id in &cancelled {
                tx.execute(
                    "UPDATE task_leases SET status='revoked',ended_at_ms=?1 \
                     WHERE swarm_id=?2 AND status='active'",
                    params![now_ms, id],
                )
                .map_err(tx_err)?;
                tx.execute(
                    "UPDATE tasks SET status='cancelled',lease_id=NULL,updated_at_ms=?1 \
                     WHERE swarm_id=?2 AND status NOT IN ('completed','cancelled')",
                    params![now_ms, id],
                )
                .map_err(tx_err)?;
                tx.execute(
                    "UPDATE swarm_members SET status='stopped',updated_at_ms=?1 \
                     WHERE swarm_id=?2 AND status != 'stopped'",
                    params![now_ms, id],
                )
                .map_err(tx_err)?;
                tx.execute(
                    "UPDATE swarms SET state='cancelled',updated_at_ms=?1 \
                     WHERE id=?2 AND state NOT IN ('completed','failed','cancelled')",
                    params![now_ms, id],
                )
                .map_err(tx_err)?;
                tx.execute(
                    "UPDATE delegations SET status='cancelled',decision_by=?1,decision_reason=?2,\
                     updated_at_ms=?3 WHERE parent_swarm_id=?4 AND status IN ('active','rework')",
                    params![decided_by, reason, now_ms, id],
                )
                .map_err(tx_err)?;
            }
            events.push(NewEvent::new(
                "delegation.cancelled",
                json!({
                    "delegationId": delegation_id,
                    "parentSwarmId": parent_id,
                    "childSwarmId": child_id,
                    "decidedBy": decided_by,
                    "reason": reason,
                }),
            ));
            check_swarm_completion(tx, &parent_id, now_ms, &mut events)?;
            Ok((
                json!({
                    "delegationId": delegation_id,
                    "parentSwarmId": parent_id,
                    "childSwarmId": child_id,
                    "status": "cancelled",
                    "cancelledSwarmIds": cancelled,
                }),
                events,
            ))
        }
        "rework" => {
            if child_state != "completed" && child_state != "failed" {
                return Err(conflict(format!(
                    "cannot return rework to swarm in state {child_state}; it must finish first"
                )));
            }
            if reason.trim().is_empty() {
                return Err(invalid("rework requires a non-empty reason"));
            }
            tx.execute(
                "UPDATE delegations SET status='rework',decision_by=?1,decision_reason=?2,\
                 summary=?3,updated_at_ms=?4 WHERE id=?5",
                params![decided_by, reason, summary, now_ms, delegation_id],
            )
            .map_err(tx_err)?;
            tx.execute(
                "UPDATE swarms SET state='running',updated_at_ms=?1 WHERE id=?2",
                params![now_ms, child_id],
            )
            .map_err(tx_err)?;
            tx.execute(
                "UPDATE swarm_members SET status='idle',updated_at_ms=?1 \
                 WHERE swarm_id=?2 AND status IN ('paused','stopped')",
                params![now_ms, child_id],
            )
            .map_err(tx_err)?;
            let task_id = format!("t-{}", uuid_v4());
            let title = format!("Rework requested by parent: {}", objective);
            tx.execute(
                "INSERT INTO tasks(id,swarm_id,title,description,status,priority,risk,\
                 attempt,max_attempts,acceptance_json,required_capabilities_json,created_at_ms,updated_at_ms) \
                 VALUES(?1,?2,?3,?4,'pending',10,'medium',0,NULL,?5,'[]',?6,?6)",
                params![
                    task_id,
                    child_id,
                    title,
                    reason,
                    acceptance_json,
                    now_ms
                ],
            )
            .map_err(tx_err)?;
            events.push(NewEvent::new(
                "task.created",
                json!({
                    "taskId": task_id,
                    "swarmId": child_id,
                    "title": title,
                    "risk": "medium",
                    "priority": 10,
                    "dependsOn": [],
                    "requiredCapabilities": [],
                    "maxAttempts": Value::Null,
                    "fromDelegation": delegation_id,
                }),
            ));
            events.push(NewEvent::new(
                "delegation.rework",
                json!({
                    "delegationId": delegation_id,
                    "parentSwarmId": parent_id,
                    "childSwarmId": child_id,
                    "decidedBy": decided_by,
                    "reason": reason,
                    "reworkTaskId": task_id,
                }),
            ));
            schedule_swarm(tx, &child_id, now_ms, &mut events)?;
            Ok((
                json!({
                    "delegationId": delegation_id,
                    "parentSwarmId": parent_id,
                    "childSwarmId": child_id,
                    "status": "rework",
                    "reworkTaskId": task_id,
                }),
                events,
            ))
        }
        _ => unreachable!(),
    }
}

fn budget_status(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let (budget, spent): (f64, f64) = conn
        .query_row(
            "SELECT budget_cny,spent_cny FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(internal)?
        .ok_or_else(|| not_found("swarm not found"))?;
    let members = list_rows(
        conn,
        "SELECT id,budget_cny,spent_cny FROM swarm_members WHERE swarm_id=?1 ORDER BY created_at_ms",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "memberId": r.get::<_, String>(0)?,
                "budgetCny": r.get::<_, f64>(1)?,
                "spentCny": r.get::<_, f64>(2)?,
            }))
        },
    )?;
    let reserved: f64 = conn
        .query_row(
            "SELECT COALESCE(SUM(CASE WHEN d.budget_cny>c.spent_cny THEN d.budget_cny-c.spent_cny ELSE 0 END),0) \
             FROM delegations d JOIN swarms c ON c.id=d.child_swarm_id \
             WHERE d.parent_swarm_id=?1 AND d.status IN ('active','rework')",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let descendant_spent: f64 = conn
        .query_row(
            "WITH RECURSIVE tree(id) AS ( \
               SELECT id FROM swarms WHERE parent_swarm_id=?1 \
               UNION ALL \
               SELECT s.id FROM swarms s JOIN tree t ON s.parent_swarm_id=t.id) \
             SELECT COALESCE(SUM(direct_spent_cny),0) FROM swarms WHERE id IN (SELECT id FROM tree)",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let allocated: Option<f64> = conn
        .query_row(
            "SELECT budget_cny FROM delegations WHERE child_swarm_id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let tasks = list_rows(
        conn,
        "SELECT id,budget_cny,spent_cny,status FROM tasks WHERE swarm_id=?1 ORDER BY created_at_ms, id",
        &[&swarm_id],
        |r| {
            let budget = r.get::<_, f64>(1)?;
            let spent = r.get::<_, f64>(2)?;
            Ok(json!({
                "taskId": r.get::<_, String>(0)?,
                "budgetCny": budget,
                "spentCny": spent,
                "remainingCny": if budget > 0.0 { (budget - spent).max(0.0) } else { -1.0 },
                "status": r.get::<_, String>(3)?,
            }))
        },
    )?;
    Ok(json!({
        "swarmId": swarm_id,
        "budgetCny": budget,
        "spentCny": spent,
        "remainingCny": if budget > 0.0 { (budget - spent).max(0.0) } else { -1.0 },
        "reservedBudgetCny": reserved,
        "unreservedCny": if budget > 0.0 { (budget - spent - reserved).max(0.0) } else { -1.0 },
        "descendantSpentCny": descendant_spent,
        "delegatedBudgetCny": allocated,
        "members": members,
        "tasks": tasks,
    }))
}

#[test]
fn hq_audit_scopes_before_paging() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(r#"
        CREATE TABLE events(seq INTEGER PRIMARY KEY,event_id TEXT,occurred_at_ms INTEGER,
            kind TEXT,actor_json TEXT,payload_json TEXT,swarm_id TEXT,task_id TEXT);
        INSERT INTO events VALUES
        (1,'a',1,'agent.denied','{}','{"swarmId":"s","memberId":"m","taskId":"t"}','s','t'),
        (2,'b',2,'approval.decided','{}','{"swarmId":"s","decidedBy":"m","taskId":"t","approved":false}','s','t'),
        (3,'c',3,'approval.decided','{}','{"swarmId":"s","decidedBy":"m","taskId":"t","approved":true}','s','t'),
        (4,'d',4,'agent.denied','{}','{"swarmId":"s2","memberId":"m","taskId":"t"}','s2','t'),
        (5,'e',5,'agent.denied','{}','{"swarmId":"s","memberId":"m2","taskId":"t"}','s','t'),
        (6,'f',6,'agent.denied','{}','{"swarmId":"s","memberId":"m","taskId":"t2"}','s','t2');
    "#).unwrap();
    let mut params = json!({"strictScope":true,"swarmId":"s","memberId":"m","taskId":"t",
        "deniedOnly":true,"newestFirst":true,"limit":1});
    assert_eq!(audit_query(&conn, &params).unwrap()["nextCursor"], 2);
    params["beforeSeq"] = json!(2);
    assert_eq!(audit_query(&conn, &params).unwrap()["nextCursor"], 1);
    assert_eq!(audit_query(&conn, &json!({"limit":1})).unwrap()["nextCursor"], 1);
}

fn query_audit_events(
    conn: &Connection,
    params: &Value,
    max_limit: i64,
    default_limit: i64,
) -> Result<Vec<Value>, RpcError> {
    use rusqlite::types::Value as SqlValue;
    let object = obj(params)?;
    let after_seq = opt_i64(object, "afterSeq", 0)?.max(0);
    let before_seq = match object.get("beforeSeq") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_i64()
                .filter(|v| *v >= 0)
                .ok_or_else(|| invalid("beforeSeq must be a non-negative integer"))?,
        ),
    };
    let limit = opt_i64(object, "limit", default_limit)?.clamp(1, max_limit);
    let mut clauses = vec!["seq > ?".to_string()];
    let mut binds: Vec<SqlValue> = vec![SqlValue::Integer(after_seq)];
    if let Some(before) = before_seq {
        clauses.push("seq < ?".into());
        binds.push(SqlValue::Integer(before));
    }
    // NewEvent's optional index columns can be NULL. Match structured IDs
    // before LIMIT, never a project ID mentioned in another project's text.
    if params["strictScope"] == true {
        clauses.push("json_extract(payload_json,'$.swarmId') = ?".into());
        binds.push(SqlValue::Text(req_str(object, "swarmId")?.to_owned()));
        if let Some(id) = opt_str(object, "taskId") {
            clauses.push("(? IN (json_extract(payload_json,'$.taskId'), json_extract(payload_json,'$.parentTaskId'))
                OR EXISTS (SELECT 1 FROM json_each(payload_json,'$.exhaustedTaskIds') WHERE value = ?))".into());
            binds.extend([SqlValue::Text(id.into()), SqlValue::Text(id.into())]);
        }
        if let Some(id) = opt_str(object, "memberId") {
            clauses.push("(? IN (json_extract(actor_json,'$.id'),json_extract(payload_json,'$.actor.id'),json_extract(payload_json,'$.actor'))
                OR EXISTS (SELECT 1 FROM json_each(payload_json) WHERE (key LIKE '%memberId'
                    OR key IN ('requestedBy','decidedBy','reviewedBy','updatedBy','evaluatedBy')) AND value = ?))".into());
            binds.extend([SqlValue::Text(id.into()), SqlValue::Text(id.into())]);
        }
    } else {
        if let Some(swarm_id) = opt_str(object, "swarmId") {
            clauses.push("(swarm_id = ? OR payload_json LIKE ?)".into());
            binds.push(SqlValue::Text(swarm_id.to_string()));
            binds.push(SqlValue::Text(format!("%{swarm_id}%")));
        }
        if let Some(task_id) = opt_str(object, "taskId") {
            clauses.push("(task_id = ? OR payload_json LIKE ?)".into());
            binds.push(SqlValue::Text(task_id.to_string()));
            binds.push(SqlValue::Text(format!("%{task_id}%")));
        }
        if let Some(member_id) = opt_str(object, "memberId") {
            clauses.push("payload_json LIKE ?".into());
            binds.push(SqlValue::Text(format!("%{member_id}%")));
        }
    }
    if params["deniedOnly"] == true {
        clauses.push("(kind GLOB '*.denied' OR kind GLOB '*.rejected' OR (kind='approval.decided' AND json_type(payload_json,'$.approved')='false'))".into());
    }
    if let Some(actor) = opt_str(object, "actor") {
        clauses.push("actor_json LIKE ?".into());
        binds.push(SqlValue::Text(format!("%{actor}%")));
    }
    if let Some(kind) = opt_str(object, "kind") {
        if let Some(prefix) = kind.strip_suffix('*') {
            clauses.push("kind LIKE ?".into());
            binds.push(SqlValue::Text(format!("{prefix}%")));
        } else {
            clauses.push("kind = ?".into());
            binds.push(SqlValue::Text(kind.to_string()));
        }
    }
    if let Some(kinds) = object.get("kinds") {
        let list = string_list(Some(kinds), "kinds")?;
        if !list.is_empty() {
            let placeholders = vec!["?"; list.len()].join(",");
            clauses.push(format!("kind IN ({placeholders})"));
            for kind in list {
                binds.push(SqlValue::Text(kind));
            }
        }
    }
    if let Some(since) = object.get("sinceMs") {
        let since = since
            .as_i64()
            .ok_or_else(|| invalid("sinceMs must be an integer"))?;
        clauses.push("occurred_at_ms >= ?".into());
        binds.push(SqlValue::Integer(since));
    }
    if let Some(until) = object.get("untilMs") {
        let until = until
            .as_i64()
            .ok_or_else(|| invalid("untilMs must be an integer"))?;
        clauses.push("occurred_at_ms <= ?".into());
        binds.push(SqlValue::Integer(until));
    }
    let sql = format!(
        "SELECT seq,event_id,occurred_at_ms,kind,actor_json,payload_json FROM events \
         WHERE {} ORDER BY seq {} LIMIT ?",
        clauses.join(" AND "),
        if params["newestFirst"] == true { "DESC" } else { "ASC" }
    );
    binds.push(SqlValue::Integer(limit));
    let mut stmt = conn.prepare(&sql).map_err(internal)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(binds.iter()), |r| {
            Ok(json!({
                "seq": r.get::<_, i64>(0)?,
                "eventId": r.get::<_, String>(1)?,
                "occurredAtMs": r.get::<_, i64>(2)?,
                "kind": r.get::<_, String>(3)?,
                "actor": parse_json(&r.get::<_, String>(4)?),
                "payload": parse_json(&r.get::<_, String>(5)?),
            }))
        })
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    Ok(rows)
}

fn audit_query(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let rows = query_audit_events(conn, params, 5000, 500)?;
    let last_seq = rows.last().and_then(|r| r["seq"].as_i64()).unwrap_or(0);
    Ok(json!({ "events": rows, "count": rows.len(), "nextCursor": last_seq }))
}

fn audit_export(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let rows = query_audit_events(conn, params, 100_000, 50_000)?;
    let last_seq = rows.last().and_then(|r| r["seq"].as_i64()).unwrap_or(0);
    Ok(json!({
        "exportedAtMs": crate::util::now_ms(),
        "format": "json",
        "filtered": true,
        "redaction": "events are stored redacted; credentials and private message bodies are not expanded",
        "count": rows.len(),
        "nextCursor": last_seq,
        "events": rows,
    }))
}

fn list_deliverables(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let rows = list_rows(
        conn,
        "SELECT d.id,d.task_id,d.member_id,d.kind,d.digest,d.ref_uri,d.summary,d.evidence_json,d.created_at_ms \
         FROM deliverables d WHERE d.swarm_id=?1 ORDER BY d.created_at_ms DESC, d.id",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "deliverableId": r.get::<_, String>(0)?,
                "taskId": r.get::<_, String>(1)?,
                "memberId": r.get::<_, Option<String>>(2)?,
                "kind": r.get::<_, String>(3)?,
                "digest": r.get::<_, Option<String>>(4)?,
                "refUri": r.get::<_, Option<String>>(5)?,
                "summary": r.get::<_, String>(6)?,
                "evidence": parse_json(&r.get::<_, String>(7)?),
                "createdAtMs": r.get::<_, i64>(8)?,
            }))
        },
    )?;
    Ok(json!({ "swarmId": swarm_id, "deliverables": rows }))
}

fn register_secret(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let name = req_str(object, "name")?;
    let source = match opt_str(object, "source").unwrap_or("env_file") {
        "env_file" => "env_file",
        "environment" => "environment",
        other => return Err(invalid(format!("unknown secret source {other:?}"))),
    };
    let variable = opt_str(object, "variable").unwrap_or(name);
    if !crate::secrets::valid_variable_name(variable) {
        return Err(invalid(
            "variable must be a valid environment variable name",
        ));
    }
    let swarm_id = opt_str(object, "swarmId");
    if let Some(swarm_id) = swarm_id {
        if !swarm_exists(tx, swarm_id)? {
            return Err(not_found("swarm not found"));
        }
    }
    let allowed_hosts = string_list(object.get("allowedHosts"), "allowedHosts")?;
    for host in &allowed_hosts {
        if host.contains('/') || host.contains("://") || host.chars().any(char::is_whitespace) {
            return Err(invalid("allowedHosts entries must be host or host:port"));
        }
    }
    let inject_header = opt_str(object, "injectHeader").unwrap_or("Authorization");
    if inject_header.contains(['\r', '\n', ':']) {
        return Err(invalid("injectHeader is not a valid header name"));
    }
    let inject_format = opt_str(object, "injectFormat").unwrap_or("Bearer {value}");
    if !inject_format.contains("{value}") {
        return Err(invalid("injectFormat must contain {value}"));
    }
    if inject_format.contains('\r') || inject_format.contains('\n') {
        return Err(invalid("injectFormat must be single-line"));
    }
    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM secret_refs WHERE name=?1",
            params![name],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    if let Some(existing) = existing {
        return Err(conflict(format!(
            "secret reference {name} already exists ({existing})"
        )));
    }
    let id = format!("sec-{}", uuid_v4());
    tx.execute(
        "INSERT INTO secret_refs(id,name,source,variable,swarm_id,created_at_ms,allowed_hosts_json,inject_header,inject_format) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            id,
            name,
            source,
            variable,
            swarm_id,
            now_ms,
            json_array(&allowed_hosts),
            inject_header,
            inject_format
        ],
    )
    .map_err(tx_err)?;
    // Events never contain secret values, only the reference metadata.
    let events = vec![NewEvent::new(
        "secret.registered",
        json!({
            "secretId": id,
            "name": name,
            "source": source,
            "variable": variable,
            "swarmId": swarm_id,
            "allowedHosts": allowed_hosts,
            "injectHeader": inject_header,
        }),
    )];
    Ok((
        json!({
            "secretId": id,
            "name": name,
            "source": source,
            "variable": variable,
            "allowedHosts": allowed_hosts,
            "injectHeader": inject_header,
        }),
        events,
    ))
}

fn revoke_secret(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let name = req_str(object, "name")?;
    let deleted = tx
        .execute("DELETE FROM secret_refs WHERE name=?1", params![name])
        .map_err(tx_err)?;
    if deleted == 0 {
        return Err(not_found("secret reference not found"));
    }
    let events = vec![NewEvent::new(
        "secret.revoked",
        json!({ "name": name, "atMs": now_ms }),
    )];
    Ok((json!({ "name": name, "revoked": true }), events))
}

fn list_secrets(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = opt_str(object, "swarmId");
    let sql = if swarm_id.is_some() {
        "SELECT id,name,source,variable,swarm_id,created_at_ms,allowed_hosts_json,inject_header FROM secret_refs WHERE swarm_id=?1 ORDER BY name"
    } else {
        "SELECT id,name,source,variable,swarm_id,created_at_ms,allowed_hosts_json,inject_header FROM secret_refs ORDER BY name"
    };
    let mapper = |r: &rusqlite::Row<'_>| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
        ))
    };
    let rows: Vec<(
        String,
        String,
        String,
        String,
        Option<String>,
        i64,
        String,
        String,
    )> = if let Some(swarm_id) = swarm_id {
        let mut stmt = conn.prepare(sql).map_err(internal)?;
        let mapped = stmt
            .query_map(params![swarm_id], mapper)
            .map_err(internal)?;
        mapped.collect::<Result<Vec<_>, _>>().map_err(internal)?
    } else {
        let mut stmt = conn.prepare(sql).map_err(internal)?;
        let mapped = stmt.query_map([], mapper).map_err(internal)?;
        mapped.collect::<Result<Vec<_>, _>>().map_err(internal)?
    };
    let env_file = crate::secrets::default_env_file();
    let secrets = rows
        .into_iter()
        .map(
            |(
                id,
                name,
                source,
                variable,
                swarm_id,
                created_at_ms,
                allowed_hosts_json,
                inject_header,
            )| {
                let available = matches!(
                    crate::secrets::resolve_value(&source, &variable, &env_file),
                    Ok(Some(_))
                );
                json!({
                    "secretId": id,
                    "name": name,
                    "source": source,
                    "variable": variable,
                    "swarmId": swarm_id,
                    "available": available,
                    "allowedHosts": parse_json(&allowed_hosts_json),
                    "injectHeader": inject_header,
                    "createdAtMs": created_at_ms,
                })
            },
        )
        .collect::<Vec<_>>();
    Ok(json!({ "secrets": secrets }))
}

fn list_rows(
    conn: &Connection,
    sql: &str,
    map_params: &[&dyn rusqlite::ToSql],
    mapper: impl Fn(&rusqlite::Row<'_>) -> rusqlite::Result<Value>,
) -> Result<Vec<Value>, RpcError> {
    let mut stmt = conn.prepare(sql).map_err(internal)?;
    let rows = stmt
        .query_map(map_params, |row| mapper(row))
        .map_err(internal)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(internal)
}

fn list_swarms(conn: &Connection) -> Result<Value, RpcError> {
    let rows = list_rows(
        conn,
        "SELECT id,goal,autonomy,topology,state,budget_cny,spent_cny,max_members,max_concurrency,max_attempts,\
         recursion_depth,parent_swarm_id,integration_branch,created_at_ms,updated_at_ms,template_id,template_version \
         FROM swarms ORDER BY created_at_ms ASC, id ASC",
        &[],
        |r| {
            Ok(json!({
                "swarmId": r.get::<_, String>(0)?,
                "goal": r.get::<_, String>(1)?,
                "autonomy": r.get::<_, String>(2)?,
                "topology": r.get::<_, String>(3)?,
                "state": r.get::<_, String>(4)?,
                "budgetCny": r.get::<_, f64>(5)?,
                "spentCny": r.get::<_, f64>(6)?,
                "maxMembers": r.get::<_, i64>(7)?,
                "maxConcurrency": r.get::<_, i64>(8)?,
                "maxAttempts": r.get::<_, i64>(9)?,
                "recursionDepth": r.get::<_, i64>(10)?,
                "parentSwarmId": r.get::<_, Option<String>>(11)?,
                "integrationBranch": r.get::<_, Option<String>>(12)?,
                "createdAtMs": r.get::<_, i64>(13)?,
                "updatedAtMs": r.get::<_, i64>(14)?,
                "templateId": r.get::<_, Option<String>>(15)?,
                "templateVersion": r.get::<_, Option<i64>>(16)?,
            }))
        },
    )?;
    Ok(json!({ "swarms": rows }))
}

fn get_swarm(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let mut swarm = conn
        .query_row(
            "SELECT id,goal,goal_version,acceptance_json,autonomy,topology,state,budget_cny,spent_cny,\
             max_members,max_concurrency,max_attempts,recursion_depth,parent_swarm_id,integration_branch,\
             created_at_ms,updated_at_ms,template_id,template_version,allowed_action_kinds_json FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| {
                Ok(json!({
                    "swarmId": r.get::<_, String>(0)?,
                    "goal": r.get::<_, String>(1)?,
                    "goalVersion": r.get::<_, i64>(2)?,
                    "acceptance": parse_json(&r.get::<_, String>(3)?),
                    "autonomy": r.get::<_, String>(4)?,
                    "topology": r.get::<_, String>(5)?,
                    "state": r.get::<_, String>(6)?,
                    "budgetCny": r.get::<_, f64>(7)?,
                    "spentCny": r.get::<_, f64>(8)?,
                    "maxMembers": r.get::<_, i64>(9)?,
                    "maxConcurrency": r.get::<_, i64>(10)?,
                    "maxAttempts": r.get::<_, i64>(11)?,
                    "recursionDepth": r.get::<_, i64>(12)?,
                    "parentSwarmId": r.get::<_, Option<String>>(13)?,
                    "integrationBranch": r.get::<_, Option<String>>(14)?,
                    "createdAtMs": r.get::<_, i64>(15)?,
                    "updatedAtMs": r.get::<_, i64>(16)?,
                    "templateId": r.get::<_, Option<String>>(17)?,
                    "templateVersion": r.get::<_, Option<i64>>(18)?,
                    "allowedActionKinds": r
                        .get::<_, Option<String>>(19)?
                        .map(|text| parse_json(&text)),
                }))
            },
        )
        .optional()
        .map_err(internal)?
        .ok_or_else(|| not_found("swarm not found"))?;
    let pause_detail = if matches!(swarm["state"].as_str(), Some("paused" | "pause_requested")) {
        load_swarm_pause_detail(conn, &swarm_id)?
    } else {
        None
    };
    swarm["pauseReason"] = pause_detail
        .as_ref()
        .and_then(|detail| detail.get("reason"))
        .cloned()
        .unwrap_or(Value::Null);
    swarm["blockedReason"] = pause_detail
        .as_ref()
        .and_then(|detail| detail.get("blockedReason"))
        .cloned()
        .unwrap_or(Value::Null);
    swarm["pauseDetail"] = pause_detail.unwrap_or(Value::Null);
    let members = list_rows(
        conn,
        "SELECT id,role,kind,name,capabilities_json,allowed_dirs_json,allowed_tools_json,model,status,\
         last_heartbeat_ms,budget_cny,spent_cny FROM swarm_members WHERE swarm_id=?1 ORDER BY created_at_ms",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "memberId": r.get::<_, String>(0)?,
                "role": r.get::<_, String>(1)?,
                "kind": r.get::<_, String>(2)?,
                "name": r.get::<_, String>(3)?,
                "capabilities": parse_json(&r.get::<_, String>(4)?),
                "allowedDirs": parse_json(&r.get::<_, String>(5)?),
                "allowedTools": parse_json(&r.get::<_, String>(6)?),
                "model": r.get::<_, Option<String>>(7)?,
                "status": r.get::<_, String>(8)?,
                "lastHeartbeatMs": r.get::<_, Option<i64>>(9)?,
                "budgetCny": r.get::<_, f64>(10)?,
                "spentCny": r.get::<_, f64>(11)?,
            }))
        },
    )?;
    let tasks = list_rows(
        conn,
        "SELECT id,title,status,risk,priority,assignee_member_id,attempt,max_attempts,branch,review_passed,\
         reviewed_by,lease_id FROM tasks WHERE swarm_id=?1 ORDER BY created_at_ms ASC, id ASC",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "taskId": r.get::<_, String>(0)?,
                "title": r.get::<_, String>(1)?,
                "status": r.get::<_, String>(2)?,
                "risk": r.get::<_, String>(3)?,
                "priority": r.get::<_, i64>(4)?,
                "assigneeMemberId": r.get::<_, Option<String>>(5)?,
                "attempt": r.get::<_, i64>(6)?,
                "maxAttempts": r.get::<_, Option<i64>>(7)?,
                "branch": r.get::<_, Option<String>>(8)?,
                "reviewPassed": r.get::<_, i64>(9)? != 0,
                "reviewedBy": r.get::<_, Option<String>>(10)?,
                "leaseId": r.get::<_, Option<String>>(11)?,
            }))
        },
    )?;
    let criteria = list_rows(
        conn,
        "SELECT a.criterion_id,a.status,a.evidence_json,a.updated_by,a.updated_at_ms FROM acceptance_states a \
         WHERE a.swarm_id=?1 ORDER BY a.criterion_id",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "criterionId": r.get::<_, String>(0)?,
                "status": r.get::<_, String>(1)?,
                "evidence": parse_json(&r.get::<_, String>(2)?),
                "updatedBy": r.get::<_, Option<String>>(3)?,
                "updatedAtMs": r.get::<_, i64>(4)?,
            }))
        },
    )?;
    Ok(json!({
        "swarm": swarm,
        "owner": {"memberId":direct::owner(swarm_id),"role":"owner","kind":"human","name":"Owner"},
        "members": members,
        "tasks": tasks,
        "acceptanceStates": criteria,
    }))
}

fn list_tasks(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let tasks = list_rows(
        conn,
        "SELECT id,title,description,status,risk,priority,assignee_member_id,attempt,max_attempts,\
         acceptance_json,required_capabilities_json,branch,worktree_path,review_passed,reviewed_by,lease_id,\
         created_at_ms,updated_at_ms,budget_cny,spent_cny,required_dirs_json,required_tools_json,interactive,cpu,memory_mb,gpu,(SELECT COALESCE(json_group_array(depends_on_task_id),'[]') FROM task_dependencies d WHERE d.task_id=tasks.id) FROM tasks WHERE swarm_id=?1 ORDER BY created_at_ms ASC, id ASC",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "taskId": r.get::<_, String>(0)?,
                "title": r.get::<_, String>(1)?,
                "description": r.get::<_, String>(2)?,
                "status": r.get::<_, String>(3)?,
                "risk": r.get::<_, String>(4)?,
                "priority": r.get::<_, i64>(5)?,
                "assigneeMemberId": r.get::<_, Option<String>>(6)?,
                "attempt": r.get::<_, i64>(7)?,
                "maxAttempts": r.get::<_, Option<i64>>(8)?,
                "acceptance": parse_json(&r.get::<_, String>(9)?),
                "requiredCapabilities": parse_json(&r.get::<_, String>(10)?),
                "branch": r.get::<_, Option<String>>(11)?,
                "worktreePath": r.get::<_, Option<String>>(12)?,
                "reviewPassed": r.get::<_, i64>(13)? != 0,
                "reviewedBy": r.get::<_, Option<String>>(14)?,
                "leaseId": r.get::<_, Option<String>>(15)?,
                "createdAtMs": r.get::<_, i64>(16)?,
                "updatedAtMs": r.get::<_, i64>(17)?,
                "budgetCny": r.get::<_, f64>(18)?,
                "spentCny": r.get::<_, f64>(19)?,
                "requiredDirs": parse_json(&r.get::<_, String>(20)?),
                "requiredTools": parse_json(&r.get::<_, String>(21)?),
                "interactive": r.get::<_, i64>(22)? != 0,
                "cpu": r.get::<_, i64>(23)?,
                "memoryMb": r.get::<_, i64>(24)?,
                "gpu": r.get::<_, i64>(25)?,
                "dependencies": parse_json(&r.get::<_, String>(26)?),
            }))
        },
    )?;
    Ok(json!({ "swarmId": swarm_id, "tasks": tasks }))
}

fn get_task(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let task_id = req_str(object, "taskId")?;
    let task = conn
        .query_row(
            "SELECT id,swarm_id,title,description,status,risk,priority,assignee_member_id,attempt,\
             max_attempts,acceptance_json,required_capabilities_json,branch,worktree_path,review_passed,\
             reviewed_by,lease_id,created_at_ms,updated_at_ms,budget_cny,spent_cny,required_dirs_json,required_tools_json,interactive,cpu,memory_mb,gpu FROM tasks WHERE id=?1",
            params![task_id],
            |r| {
                Ok(json!({
                    "taskId": r.get::<_, String>(0)?,
                    "swarmId": r.get::<_, String>(1)?,
                    "title": r.get::<_, String>(2)?,
                    "description": r.get::<_, String>(3)?,
                    "status": r.get::<_, String>(4)?,
                    "risk": r.get::<_, String>(5)?,
                    "priority": r.get::<_, i64>(6)?,
                    "assigneeMemberId": r.get::<_, Option<String>>(7)?,
                    "attempt": r.get::<_, i64>(8)?,
                    "maxAttempts": r.get::<_, Option<i64>>(9)?,
                    "acceptance": parse_json(&r.get::<_, String>(10)?),
                    "requiredCapabilities": parse_json(&r.get::<_, String>(11)?),
                    "branch": r.get::<_, Option<String>>(12)?,
                    "worktreePath": r.get::<_, Option<String>>(13)?,
                    "reviewPassed": r.get::<_, i64>(14)? != 0,
                    "reviewedBy": r.get::<_, Option<String>>(15)?,
                    "leaseId": r.get::<_, Option<String>>(16)?,
                    "createdAtMs": r.get::<_, i64>(17)?,
                    "updatedAtMs": r.get::<_, i64>(18)?,
                    "budgetCny": r.get::<_, f64>(19)?,
                    "spentCny": r.get::<_, f64>(20)?,
                    "requiredDirs": parse_json(&r.get::<_, String>(21)?),
                    "requiredTools": parse_json(&r.get::<_, String>(22)?),
                    "interactive": r.get::<_, i64>(23)? != 0,
                    "cpu": r.get::<_, i64>(24)?,
                    "memoryMb": r.get::<_, i64>(25)?,
                    "gpu": r.get::<_, i64>(26)?,
                }))
            },
        )
        .optional()
        .map_err(internal)?
        .ok_or_else(|| not_found("task not found"))?;
    let dependencies = list_rows(
        conn,
        "SELECT depends_on_task_id FROM task_dependencies WHERE task_id=?1 ORDER BY depends_on_task_id",
        &[&task_id],
        |r| Ok(Value::String(r.get::<_, String>(0)?)),
    )?;
    let deliverables = list_rows(
        conn,
        "SELECT id,member_id,kind,digest,ref_uri,summary,evidence_json,created_at_ms FROM deliverables \
         WHERE task_id=?1 ORDER BY created_at_ms, id",
        &[&task_id],
        |r| {
            Ok(json!({
                "deliverableId": r.get::<_, String>(0)?,
                "memberId": r.get::<_, Option<String>>(1)?,
                "kind": r.get::<_, String>(2)?,
                "digest": r.get::<_, Option<String>>(3)?,
                "refUri": r.get::<_, Option<String>>(4)?,
                "summary": r.get::<_, String>(5)?,
                "evidence": parse_json(&r.get::<_, String>(6)?),
                "createdAtMs": r.get::<_, i64>(7)?,
            }))
        },
    )?;
    let attempts = list_rows(
        conn,
        "SELECT attempt,member_id,reason,model,started_at_ms,ended_at_ms,result,evidence_json \
         FROM task_attempts WHERE task_id=?1 ORDER BY attempt ASC",
        &[&task_id],
        |r| {
            Ok(json!({
                "attempt": r.get::<_, i64>(0)?,
                "memberId": r.get::<_, Option<String>>(1)?,
                "reason": r.get::<_, Option<String>>(2)?,
                "model": r.get::<_, Option<String>>(3)?,
                "startedAtMs": r.get::<_, i64>(4)?,
                "endedAtMs": r.get::<_, Option<i64>>(5)?,
                "result": r.get::<_, Option<String>>(6)?,
                "evidence": parse_json(&r.get::<_, String>(7)?),
            }))
        },
    )?;
    let leases = list_rows(
        conn,
        "SELECT lease_id,member_id,attempt,fencing_token,expires_at_ms,status,created_at_ms,ended_at_ms,\
         last_progress_at_ms,stalled_notified_at_ms,stalled_escalated_at_ms \
         FROM task_leases WHERE task_id=?1 ORDER BY created_at_ms",
        &[&task_id],
        |r| {
            Ok(json!({
                "leaseId": r.get::<_, String>(0)?,
                "memberId": r.get::<_, String>(1)?,
                "attempt": r.get::<_, i64>(2)?,
                "fencingToken": r.get::<_, i64>(3)?,
                "expiresAtMs": r.get::<_, i64>(4)?,
                "status": r.get::<_, String>(5)?,
                "createdAtMs": r.get::<_, i64>(6)?,
                "endedAtMs": r.get::<_, Option<i64>>(7)?,
                "lastProgressAtMs": r.get::<_, Option<i64>>(8)?,
                "stalledNotifiedAtMs": r.get::<_, Option<i64>>(9)?,
                "stalledEscalatedAtMs": r.get::<_, Option<i64>>(10)?,
            }))
        },
    )?;
    Ok(json!({
        "task": task,
        "dependencies": dependencies,
        "deliverables": deliverables,
        "attempts": attempts,
        "leases": leases,
        "humanHandoff": human::latest(conn, task_id)?,
    }))
}

fn list_messages(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let recipient = opt_str(object, "recipientMemberId");
    let sender = opt_str(object, "senderMemberId");
    let intent = opt_str(object, "intent");
    let status = opt_str(object, "status");
    let correlation = opt_str(object, "correlationId");
    let task_id = opt_str(object, "taskId");
    let rows = list_rows(
        conn,
        "SELECT id,task_id,sender_member_id,recipient_member_id,group_name,intent,correlation_id,\
         CASE WHEN sender_member_id='owner:' || swarm_id THEN json_remove(payload_json,'$.mergedKeys') \
              ELSE payload_json END,priority,idempotency_key,status,created_at_ms,expires_at_ms, \
         CASE WHEN sender_member_id='owner:' || swarm_id THEN CASE \
           WHEN status='processed' AND EXISTS (SELECT 1 FROM messages reply \
             WHERE reply.swarm_id=messages.swarm_id AND reply.recipient_member_id=messages.sender_member_id \
             AND reply.sender_member_id=messages.recipient_member_id AND reply.intent='reply' \
             AND reply.correlation_id=messages.id) THEN 'replied' \
           WHEN status='processed' THEN 'read' ELSE status END END FROM messages \
         WHERE swarm_id=?1 \
           AND (?2 IS NULL OR recipient_member_id=?2) \
           AND (?3 IS NULL OR sender_member_id=?3) \
           AND (?4 IS NULL OR intent=?4) \
           AND (?5 IS NULL OR status=?5) \
           AND (?6 IS NULL OR correlation_id=?6) \
           AND (?7 IS NULL OR task_id=?7) \
         ORDER BY priority DESC, created_at_ms ASC, id ASC",
        &[
            &swarm_id,
            &recipient,
            &sender,
            &intent,
            &status,
            &correlation,
            &task_id,
        ],
        |r| {
            Ok(json!({
                "messageId": r.get::<_, String>(0)?,
                "taskId": r.get::<_, Option<String>>(1)?,
                "senderMemberId": r.get::<_, Option<String>>(2)?,
                "recipientMemberId": r.get::<_, Option<String>>(3)?,
                "groupName": r.get::<_, Option<String>>(4)?,
                "intent": r.get::<_, String>(5)?,
                "correlationId": r.get::<_, Option<String>>(6)?,
                "payload": parse_json(&r.get::<_, String>(7)?),
                "priority": r.get::<_, i64>(8)?,
                "idempotencyKey": r.get::<_, Option<String>>(9)?,
                "status": r.get::<_, String>(10)?,
                "createdAtMs": r.get::<_, i64>(11)?,
                "expiresAtMs": r.get::<_, Option<i64>>(12)?,
                "receipt": r.get::<_, Option<String>>(13)?,
            }))
        },
    )?;
    Ok(json!({ "swarmId": swarm_id, "messages": rows }))
}

fn list_actions(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = opt_str(object, "swarmId");
    let sql = if swarm_id.is_some() {
        "SELECT id,swarm_id,task_id,actor,action_kind,risk,idempotency_key,target_service,params_digest,\
         state,authorization,approval_id,external_evidence_json,compensation_for,result_json,created_at_ms,updated_at_ms \
         FROM action_ledger WHERE swarm_id=?1 ORDER BY created_at_ms ASC, id ASC"
    } else {
        "SELECT id,swarm_id,task_id,actor,action_kind,risk,idempotency_key,target_service,params_digest,\
         state,authorization,approval_id,external_evidence_json,compensation_for,result_json,created_at_ms,updated_at_ms \
         FROM action_ledger ORDER BY created_at_ms ASC, id ASC"
    };
    let mapper = |r: &rusqlite::Row<'_>| {
        Ok(json!({
            "actionId": r.get::<_, String>(0)?,
            "swarmId": r.get::<_, Option<String>>(1)?,
            "taskId": r.get::<_, Option<String>>(2)?,
            "actor": r.get::<_, String>(3)?,
            "actionKind": r.get::<_, String>(4)?,
            "risk": r.get::<_, String>(5)?,
            "idempotencyKey": r.get::<_, Option<String>>(6)?,
            "targetService": r.get::<_, Option<String>>(7)?,
            "paramsDigest": r.get::<_, Option<String>>(8)?,
            "state": r.get::<_, String>(9)?,
            "authorization": r.get::<_, Option<String>>(10)?,
            "approvalId": r.get::<_, Option<String>>(11)?,
            "externalEvidence": parse_json(&r.get::<_, String>(12)?),
            "compensationFor": r.get::<_, Option<String>>(13)?,
            "result": parse_json(&r.get::<_, String>(14)?),
            "createdAtMs": r.get::<_, i64>(15)?,
            "updatedAtMs": r.get::<_, i64>(16)?,
        }))
    };
    let rows = if let Some(swarm_id) = swarm_id {
        list_rows(conn, sql, &[&swarm_id], mapper)?
    } else {
        list_rows(conn, sql, &[], mapper)?
    };
    Ok(json!({ "actions": rows }))
}

fn list_handoffs(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let task_id = opt_str(object, "taskId");
    let swarm_id = opt_str(object, "swarmId");
    if task_id.is_none() && swarm_id.is_none() {
        return Err(invalid("taskId or swarmId must be a non-empty string"));
    }
    let map_row = |r: &rusqlite::Row<'_>| {
        Ok(json!({
            "handoffId": r.get::<_, String>(0)?,
            "taskId": r.get::<_, String>(1)?,
            "version": r.get::<_, i64>(2)?,
            "fromMemberId": r.get::<_, Option<String>>(3)?,
            "toMemberId": r.get::<_, String>(4)?,
            "package": parse_json(&r.get::<_, String>(5)?),
            "acknowledgedAtMs": r.get::<_, Option<i64>>(6)?,
            "createdAtMs": r.get::<_, i64>(7)?,
        }))
    };
    let rows = if let Some(task_id) = task_id {
        list_rows(
            conn,
            "SELECT id,task_id,version,from_member_id,to_member_id,package_json,acknowledged_at_ms,created_at_ms \
             FROM handoff_packages WHERE task_id=?1 ORDER BY version ASC",
            &[&task_id],
            map_row,
        )?
    } else {
        let swarm_id = swarm_id.unwrap_or_default();
        list_rows(
            conn,
            "SELECT id,task_id,version,from_member_id,to_member_id,package_json,acknowledged_at_ms,created_at_ms \
             FROM handoff_packages WHERE swarm_id=?1 ORDER BY created_at_ms ASC, version ASC",
            &[&swarm_id],
            map_row,
        )?
    };
    Ok(json!({ "taskId": task_id, "swarmId": swarm_id, "handoffs": rows }))
}
pub(crate) fn sweep_exhausted_swarms(
    tx: &Transaction<'_>,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<(), RpcError> {
    let running: Vec<String> = {
        let mut stmt = tx
            .prepare(
                "SELECT s.id FROM swarms s WHERE s.state='running' AND EXISTS( \
                 SELECT 1 FROM tasks t WHERE t.swarm_id=s.id AND t.status='paused' \
                 AND t.attempt>=COALESCE(t.max_attempts,s.max_attempts)) \
                 ORDER BY s.created_at_ms ASC, s.id ASC",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    for swarm_id in running {
        maybe_pause_exhausted_swarm(tx, &swarm_id, now_ms, events)?;
    }
    Ok(())
}

pub(crate) fn sweep_expired_leases(
    tx: &Transaction<'_>,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<(), RpcError> {
    let expired: Vec<(String, String, String, String, i64)> = {
        let mut stmt = tx
            .prepare(
                "SELECT l.lease_id,l.task_id,l.swarm_id,l.member_id,l.attempt \
                 FROM task_leases l JOIN swarms s ON s.id=l.swarm_id \
                 WHERE l.status='active' AND l.expires_at_ms < ?1 \
                   AND s.state IN ('running','created')",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![now_ms], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    for (lease_id, task_id, swarm_id, member_id, attempt) in expired {
        tx.execute(
            "UPDATE task_leases SET status='expired', ended_at_ms=?1 WHERE lease_id=?2",
            params![now_ms, lease_id],
        )
        .map_err(tx_err)?;
        let max_attempts: i64 = tx
            .query_row(
                "SELECT COALESCE(t.max_attempts, s.max_attempts) FROM tasks t JOIN swarms s ON s.id=t.swarm_id WHERE t.id=?1",
                params![task_id],
                |r| r.get(0),
            )
            .unwrap_or(1);
        let exhausted = attempt >= max_attempts;
        tx.execute(
            "UPDATE task_attempts SET ended_at_ms=?1, result='lease_expired' WHERE task_id=?2 AND attempt=?3",
            params![now_ms, task_id, attempt],
        )
        .map_err(tx_err)?;
        tx.execute(
            "UPDATE swarm_members SET status='idle', updated_at_ms=?1 WHERE id=?2 AND status='busy'",
            params![now_ms, member_id],
        )
        .map_err(tx_err)?;
        tx.execute(
            "UPDATE tasks SET status=?1, assignee_member_id=NULL, lease_id=NULL, updated_at_ms=?2 WHERE id=?3",
            params![if exhausted { "paused" } else { "rework" }, now_ms, task_id],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "lease.expired",
            json!({
                "swarmId": swarm_id,
                "taskId": task_id,
                "leaseId": lease_id,
                "memberId": member_id,
                "attempt": attempt,
                "exhausted": exhausted,
            }),
        ));
        if exhausted {
            events.push(NewEvent::new(
                "task.attempts_exhausted",
                json!({ "swarmId": swarm_id, "taskId": task_id, "attempts": attempt, "maxAttempts": max_attempts }),
            ));
            maybe_pause_exhausted_swarm(tx, &swarm_id, now_ms, events)?;
        } else {
            schedule_swarm(tx, &swarm_id, now_ms, events)?;
        }
    }
    sweep_exhausted_swarms(tx, now_ms, events)?;
    Ok(())
}

pub(crate) fn sweep_expired_messages(
    tx: &Transaction<'_>,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<(), RpcError> {
    let expired: Vec<(String, String, Option<String>)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id,swarm_id,recipient_member_id FROM messages \
                 WHERE status IN ('queued','delivered') AND expires_at_ms IS NOT NULL \
                   AND expires_at_ms < ?1 ORDER BY created_at_ms ASC, id ASC",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![now_ms], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    for (message_id, swarm_id, recipient) in expired {
        tx.execute(
            "UPDATE messages SET status='expired' WHERE id=?1",
            params![message_id],
        )
        .map_err(tx_err)?;
        events.push(NewEvent::new(
            "message.expired",
            json!({
                "messageId": message_id,
                "swarmId": swarm_id,
                "recipientMemberId": recipient,
                "reason": "ttl elapsed",
            }),
        ));
    }
    Ok(())
}

fn list_workers(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let rows = list_rows(
        conn,
        "SELECT id,name,role,status,process_id,last_heartbeat_ms FROM swarm_members \
         WHERE swarm_id=?1 ORDER BY created_at_ms, id",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "memberId": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "role": r.get::<_, String>(2)?,
                "status": r.get::<_, String>(3)?,
                "processId": r.get::<_, Option<String>>(4)?,
                "lastHeartbeatMs": r.get::<_, Option<i64>>(5)?,
            }))
        },
    )?;
    Ok(json!({ "swarmId": swarm_id, "workers": rows }))
}

fn worker_assignment(
    conn: &Connection,
    root: &crate::paths::SwarmRoot,
    params: &Value,
) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let member_id = req_str(object, "memberId")?;
    let row = conn
        .query_row(
            "SELECT l.lease_id,l.fencing_token,l.expires_at_ms,t.id,t.title,t.description,t.status,\
             t.risk,t.attempt,t.branch,t.worktree_path,CASE WHEN t.workspace_kind='git' THEN s.project_root END,t.workspace_kind \
             FROM task_leases l JOIN tasks t ON t.id=l.task_id JOIN swarms s ON s.id=t.swarm_id \
             WHERE l.swarm_id=?1 AND l.member_id=?2 AND l.status='active' ORDER BY l.created_at_ms DESC LIMIT 1",
            params![swarm_id, member_id],
            |r| {
                Ok(json!({
                    "leaseId": r.get::<_, String>(0)?,
                    "fencingToken": r.get::<_, i64>(1)?,
                    "expiresAtMs": r.get::<_, i64>(2)?,
                    "taskId": r.get::<_, String>(3)?,
                    "title": r.get::<_, String>(4)?,
                    "description": r.get::<_, String>(5)?,
                    "status": r.get::<_, String>(6)?,
                    "risk": r.get::<_, String>(7)?,
                    "attempt": r.get::<_, i64>(8)?,
                    "branch": r.get::<_, Option<String>>(9)?,
                    "worktreePath": r.get::<_, Option<String>>(10)?,
                    "projectRoot": r.get::<_, Option<String>>(11)?,
                    "workspaceKind": r.get::<_, String>(12)?,
                }))
            },
        )
        .optional()
        .map_err(internal)?;
    let mut assignment = match row {
        Some(value) => value,
        None => {
            let mut idle = json!({ "swarmId": swarm_id, "memberId": member_id, "assignment": Value::Null });
            // Idle loops are supervised processes too. Let them drain before the
            // maintenance sweep changes state; never stop an active assignment.
            if !retry_exhausted_task_ids(conn, swarm_id)?.is_empty()
                && !swarm_has_progressable_work(conn, swarm_id)?
            {
                idle["stopReason"] = json!("attempts_exhausted");
            }
            return Ok(idle);
        }
    };
    // Non-code DAGs hand work forward through published reports. A general-work
    // task receives the verified report of every general-work dependency it sits
    // behind so the worker can read it from its own attempt workspace.
    if assignment["workspaceKind"] == "general" {
        let task_id = assignment["taskId"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let reports = dependency_report_handoffs(conn, root, &task_id)?;
        assignment["dependencyReports"] = Value::Array(reports);
    }
    Ok(json!({ "swarmId": swarm_id, "memberId": member_id, "assignment": assignment }))
}

/// Resolves the verified current-attempt report of each general-work dependency of
/// `task_id`.
///
/// Every identity comes from trusted Runtime tables, never from anything a worker
/// can write: `task_dependencies` for the edge, `deliverables` plus attempt-bound
/// `object_refs` (`role = 'report:<attempt>'`) for the published version, `objects`
/// for the registered size, and the content-addressed file for the bytes (re-hashed
/// here, so a missing or edited object is reported unverified rather than handed
/// over). Missing bindings are reported as `verified: false` with a reason instead
/// of failing the query; the worker driver refuses to spawn against them.
fn dependency_report_handoffs(
    conn: &Connection,
    root: &crate::paths::SwarmRoot,
    task_id: &str,
) -> Result<Vec<Value>, RpcError> {
    const MAX_HANDOFF: i64 = 16;
    // Mirrors the Runtime's 256 KiB reportText bound (`reports.rs`, and
    // `task_workspace::MAX_REPORT_BYTES` in the worker binary).
    const MAX_REPORT_BYTES: i64 = 256 * 1024;
    if task_id.is_empty() {
        return Ok(Vec::new());
    }
    let edges = list_rows(
        conn,
        "SELECT dep.id,dep.title,dep.status,dep.attempt FROM task_dependencies d \
         JOIN tasks dep ON dep.id=d.depends_on_task_id \
         WHERE d.task_id=?1 AND dep.workspace_kind='general' \
         ORDER BY d.depends_on_task_id LIMIT ?2",
        &[&task_id, &(MAX_HANDOFF + 1)],
        |r| {
            Ok(json!({
                "taskId": r.get::<_, String>(0)?,
                "title": r.get::<_, String>(1)?,
                "status": r.get::<_, String>(2)?,
                "attempt": r.get::<_, i64>(3)?,
            }))
        },
    )?;
    let store = crate::objects::ObjectStore::new(root);
    let mut reports = Vec::with_capacity(edges.len());
    for edge in edges {
        let dep_id = edge["taskId"].as_str().unwrap_or_default().to_string();
        if reports.len() as i64 >= MAX_HANDOFF {
            reports.push(json!({
                "taskId": dep_id,
                "title": edge["title"].clone(),
                "attempt": edge["attempt"].clone(),
                "deliverableId": Value::Null,
                "digest": Value::Null,
                "sizeBytes": Value::Null,
                "verified": false,
                "reason": format!("task has more than {MAX_HANDOFF} report dependencies"),
            }));
            continue;
        }
        let attempt = edge["attempt"].as_i64().unwrap_or(0);
        let unresolved = |reason: String| {
            json!({
                "taskId": dep_id,
                "title": edge["title"].clone(),
                "attempt": attempt,
                "deliverableId": Value::Null,
                "digest": Value::Null,
                "sizeBytes": Value::Null,
                "verified": false,
                "reason": reason,
            })
        };
        if edge["status"] != "completed" {
            reports.push(unresolved(format!(
                "dependency is {}, not completed",
                edge["status"].as_str().unwrap_or("unknown")
            )));
            continue;
        }
        let published: Option<(String, String, i64)> = conn
            .query_row(
                "SELECT dl.id,dl.digest,o.size FROM deliverables dl \
                 JOIN objects o ON o.digest=dl.digest \
                 WHERE dl.task_id=?1 AND dl.kind='report' AND dl.digest IS NOT NULL \
                   AND dl.ref_uri=('cas:sha256:'||dl.digest) \
                   AND EXISTS(SELECT 1 FROM object_refs r WHERE r.owner_kind='deliverable' \
                     AND r.owner_id=dl.id AND r.digest=dl.digest AND r.role=('report:'||?2)) \
                 ORDER BY dl.created_at_ms DESC,dl.rowid DESC LIMIT 1",
                params![dep_id, attempt],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(internal)?;
        let Some((deliverable_id, digest, registered_size)) = published else {
            reports.push(unresolved(format!(
                "no CAS report deliverable is bound to attempt {attempt}"
            )));
            continue;
        };
        if !(1..=MAX_REPORT_BYTES).contains(&registered_size)
            || !crate::objects::is_valid_digest(&digest)
        {
            reports.push(json!({
                "taskId": dep_id,
                "title": edge["title"].clone(),
                "attempt": attempt,
                "deliverableId": deliverable_id,
                "digest": digest,
                "sizeBytes": registered_size,
                "verified": false,
                "reason": "registered report object is empty or above the report size limit",
            }));
            continue;
        }
        match store.read_verified(&digest) {
            Ok(bytes) if bytes.len() as i64 == registered_size => {
                reports.push(json!({
                    "taskId": dep_id,
                    "title": edge["title"].clone(),
                    "attempt": attempt,
                    "deliverableId": deliverable_id,
                    "digest": digest,
                    "sizeBytes": bytes.len(),
                    "verified": true,
                    "reason": Value::Null,
                }));
            }
            Ok(bytes) => {
                reports.push(json!({
                    "taskId": dep_id,
                    "title": edge["title"].clone(),
                    "attempt": attempt,
                    "deliverableId": deliverable_id,
                    "digest": digest,
                    "sizeBytes": registered_size,
                    "verified": false,
                    "reason": format!(
                        "stored object is {} bytes but {} bytes are registered",
                        bytes.len(),
                        registered_size
                    ),
                }));
            }
            Err(error) => {
                reports.push(json!({
                    "taskId": dep_id,
                    "title": edge["title"].clone(),
                    "attempt": attempt,
                    "deliverableId": deliverable_id,
                    "digest": digest,
                    "sizeBytes": registered_size,
                    "verified": false,
                    "reason": format!("content-addressed object failed verification: {error}"),
                }));
            }
        }
    }
    Ok(reports)
}

fn worker_review_assignment(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let member_id = req_str(object, "memberId")?;
    let exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM swarm_members WHERE id=?1 AND swarm_id=?2",
            params![member_id, swarm_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if exists == 0 {
        return Err(not_found("member not found in swarm"));
    }
    let row = conn
        .query_row(
            "SELECT t.id,t.title,t.description,t.status,t.risk,t.attempt,t.assignee_member_id,\
             t.branch,t.worktree_path,CASE WHEN t.workspace_kind='git' THEN s.project_root END,t.workspace_kind \
             FROM tasks t JOIN swarms s ON s.id=t.swarm_id \
             WHERE t.swarm_id=?1 AND t.status='review' \
               AND (t.workspace_kind='git' OR EXISTS(SELECT 1 FROM swarm_members m WHERE m.id=?2 AND m.swarm_id=t.swarm_id AND (m.role IN ('reviewer','evaluator') OR EXISTS(SELECT 1 FROM json_each(m.capabilities_json) WHERE value='review')))) \
               AND (t.assignee_member_id IS NULL OR t.assignee_member_id != ?2) \
             ORDER BY t.updated_at_ms ASC, t.id ASC LIMIT 1",
            params![swarm_id, member_id],
            |r| {
                Ok(json!({
                    "taskId": r.get::<_, String>(0)?,
                    "title": r.get::<_, String>(1)?,
                    "description": r.get::<_, String>(2)?,
                    "status": r.get::<_, String>(3)?,
                    "risk": r.get::<_, String>(4)?,
                    "attempt": r.get::<_, i64>(5)?,
                    "implementerMemberId": r.get::<_, Option<String>>(6)?,
                    "branch": r.get::<_, Option<String>>(7)?,
                    "worktreePath": r.get::<_, Option<String>>(8)?,
                    "projectRoot": r.get::<_, Option<String>>(9)?,
                    "workspaceKind": r.get::<_, String>(10)?,
                }))
            },
        )
        .optional()
        .map_err(internal)?;
    let mut row = row;
    if let Some(assignment) = row.as_mut() {
        let task = assignment["taskId"].as_str().unwrap_or_default();
        // Only an actual remote reservation for this attempt allows staging a
        // CAS copy. Missing local artifacts must still fail review.
        let remote: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM remote_reservations r JOIN task_leases l ON l.lease_id=r.lease_id \
             JOIN tasks t ON t.id=r.task_id AND t.attempt=l.attempt \
             WHERE t.id=?1 AND t.workspace_kind='general' AND r.release_reason='finished')",
            [task], |r| r.get(0),
        ).map_err(internal)?;
        if remote {
            let (_, digest) = crate::reports::current_report(conn, task)?
                .ok_or_else(|| conflict("remote attempt has no verified report reference"))?;
            assignment["remoteReportDigest"] = json!(digest);
        }
    }
    Ok(json!({ "swarmId": swarm_id, "memberId": member_id, "assignment": row }))
}

fn coordinator_status(conn: &Connection, params: &Value) -> Result<Value, RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let state: Option<String> = conn
        .query_row(
            "SELECT state FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let Some(state) = state else {
        return Err(not_found("swarm not found"));
    };
    let counts = |status_list: &str| -> i64 {
        conn.query_row(
            &format!("SELECT COUNT(*) FROM tasks WHERE swarm_id=?1 AND status IN ({status_list})"),
            params![swarm_id],
            |r| r.get(0),
        )
        .unwrap_or(0)
    };
    let active_leases: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'",
            params![swarm_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    Ok(json!({
        "swarmId": swarm_id,
        "state": state,
        "pendingTasks": counts("'pending','ready','rework'"),
        "activeTasks": counts("'assigned','in_progress','blocked','review'"),
        "completedTasks": counts("'completed'"),
        "failedTasks": counts("'failed','paused'"),
        "activeLeases": active_leases,
    }))
}

/// Pauses delegated children whose parent-assigned deadline has elapsed and releases their
/// budget reservation. Descendants are paused with the same safe-pause protocol.
pub(crate) fn sweep_expired_delegations(
    tx: &Transaction<'_>,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<(), RpcError> {
    let expired: Vec<(String, String, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id,parent_swarm_id,child_swarm_id FROM delegations \
                 WHERE status IN ('active','rework') AND deadline_at_ms IS NOT NULL AND deadline_at_ms <= ?1",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![now_ms], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    for (delegation_id, parent_id, child_id) in expired {
        tx.execute(
            "UPDATE delegations SET status='expired',decision_by='runtime',\
             decision_reason='deadline exceeded',updated_at_ms=?1 WHERE id=?2",
            params![now_ms, delegation_id],
        )
        .map_err(tx_err)?;
        let mut affected = vec![child_id.clone()];
        affected.extend(descendant_swarm_ids(tx, &child_id)?);
        let mut paused = Vec::new();
        for swarm_id in affected {
            let state: String = tx
                .query_row(
                    "SELECT state FROM swarms WHERE id=?1",
                    params![swarm_id],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if !matches!(state.as_str(), "running" | "created" | "pause_requested") {
                continue;
            }
            tx.execute(
                "UPDATE task_leases SET status='revoked',ended_at_ms=?1 \
                 WHERE swarm_id=?2 AND status='active'",
                params![now_ms, swarm_id],
            )
            .map_err(tx_err)?;
            tx.execute(
                "UPDATE tasks SET status='paused',lease_id=NULL,updated_at_ms=?1 \
                 WHERE swarm_id=?2 AND status IN ('assigned','in_progress','review','blocked','ready','rework')",
                params![now_ms, swarm_id],
            )
            .map_err(tx_err)?;
            tx.execute(
                "UPDATE swarm_members SET status='paused',updated_at_ms=?1 \
                 WHERE swarm_id=?2 AND status='busy'",
                params![now_ms, swarm_id],
            )
            .map_err(tx_err)?;
            tx.execute(
                "UPDATE swarms SET state='paused',updated_at_ms=?1 WHERE id=?2",
                params![now_ms, swarm_id],
            )
            .map_err(tx_err)?;
            paused.push(swarm_id.clone());
            events.push(NewEvent::new(
                "swarm.paused",
                json!({
                    "swarmId": swarm_id,
                    "revokedLeases": 0,
                    "cascadedFrom": parent_id,
                    "reason": "delegation_deadline_exceeded",
                    "requestedBy": "runtime", "source": "delegation-policy",
                }),
            ));
        }
        events.push(NewEvent::new(
            "delegation.expired",
            json!({
                "delegationId": delegation_id,
                "parentSwarmId": parent_id,
                "childSwarmId": child_id,
                "pausedSwarmIds": paused,
            }),
        ));
    }
    Ok(())
}

/// Detects leases whose heartbeat may still be alive but which have produced no stage
/// progress for the configured stall window. Detection only emits audited events; it never
/// fabricates progress and the first notification escalates after a second stall window.
pub(crate) fn sweep_stalled_tasks(
    tx: &Transaction<'_>,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<(), RpcError> {
    let timeout_ms: i64 = tx
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM runtime_meta WHERE key='stall_timeout_ms'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?
        .unwrap_or(600_000)
        .max(1);
    let rows: Vec<(
        String,
        String,
        String,
        String,
        i64,
        i64,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    )> = {
        let mut stmt = tx
            .prepare(
                "SELECT l.lease_id,l.task_id,l.swarm_id,l.member_id,l.attempt,l.created_at_ms,\
                 l.last_progress_at_ms,l.stalled_notified_at_ms,l.stalled_escalated_at_ms \
                 FROM task_leases l JOIN swarms s ON s.id=l.swarm_id \
                 WHERE l.status='active' AND s.state IN ('running','created')",
            )
            .map_err(internal)?;
        let mapped = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        mapped
    };
    for (
        lease_id,
        task_id,
        swarm_id,
        member_id,
        attempt,
        created_at_ms,
        last_progress_at_ms,
        stalled_notified_at_ms,
        stalled_escalated_at_ms,
    ) in rows
    {
        let base = last_progress_at_ms.unwrap_or(created_at_ms);
        let stalled_for_ms = now_ms - base;
        if stalled_for_ms < timeout_ms {
            continue;
        }
        if stalled_notified_at_ms.is_none() {
            tx.execute(
                "UPDATE task_leases SET stalled_notified_at_ms=?1 WHERE lease_id=?2",
                params![now_ms, lease_id],
            )
            .map_err(tx_err)?;
            events.push(NewEvent::new(
                "task.stalled",
                json!({
                    "swarmId": swarm_id,
                    "taskId": task_id,
                    "memberId": member_id,
                    "leaseId": lease_id,
                    "attempt": attempt,
                    "stalledForMs": stalled_for_ms,
                    "timeoutMs": timeout_ms,
                    "escalated": false,
                    "note": "heartbeat/lease alone is not progress; no fabricated progress recorded",
                }),
            ));
            let heartbeat: Option<i64> = tx
                .query_row(
                    "SELECT last_heartbeat_ms FROM swarm_members WHERE id=?1",
                    params![member_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(internal)?
                .flatten();
            let heartbeat_age = heartbeat.map(|at| now_ms.saturating_sub(at));
            if heartbeat_age.is_none_or(|age| age >= timeout_ms) {
                events.push(NewEvent::new(
                    "member.heartbeat_lost",
                    json!({
                        "swarmId": swarm_id,
                        "memberId": member_id,
                        "taskId": task_id,
                        "leaseId": lease_id,
                        "lastHeartbeatMs": heartbeat,
                        "heartbeatAgeMs": heartbeat_age,
                        "timeoutMs": timeout_ms,
                    }),
                ));
            }
        } else if stalled_escalated_at_ms.is_none() {
            let since_notified = now_ms - stalled_notified_at_ms.unwrap_or(now_ms);
            if since_notified >= timeout_ms {
                tx.execute(
                    "UPDATE task_leases SET stalled_escalated_at_ms=?1 WHERE lease_id=?2",
                    params![now_ms, lease_id],
                )
                .map_err(tx_err)?;
                events.push(NewEvent::new(
                    "task.stalled_escalated",
                    json!({
                        "swarmId": swarm_id,
                        "taskId": task_id,
                        "memberId": member_id,
                        "leaseId": lease_id,
                        "attempt": attempt,
                        "stalledForMs": stalled_for_ms,
                        "timeoutMs": timeout_ms,
                        "escalated": true,
                        "suggestedActions": ["request_status", "reassign", "task.takeover", "pause"],
                        "note": "stalled despite an active lease; Coordinator/user intervention requested",
                    }),
                ));
            }
        }
    }
    Ok(())
}

/// Finalizes cooperative pause requests: all leases acknowledged/released => safe paused;
/// otherwise the grace deadline forces revocation before marking the Swarm paused.
pub(crate) fn sweep_pending_pauses(
    tx: &Transaction<'_>,
    now_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<(), RpcError> {
    interrupt::sweep(tx, now_ms, events)?;
    let pending: Vec<(String, Option<i64>)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id,pause_deadline_at_ms FROM swarms WHERE state='pause_requested' \
                 ORDER BY created_at_ms ASC, id ASC",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    for (swarm_id, deadline) in pending {
        let active_leases: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND status='active'",
                params![swarm_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        let overdue = deadline.map(|d| now_ms >= d).unwrap_or(true);
        // A deadline authorizes termination, not publication of a safe workspace.
        // The Engine signals the tree after commit. Only a subsequent sweep that
        // observes the terminal process journal can publish `paused`.
        if supervised_writers(tx, &swarm_id)? || active_writers(tx, &swarm_id)? {
            continue;
        }
        if active_leases == 0 || overdue {
            finalize_cooperative_pause(tx, &swarm_id, now_ms, overdue, events)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod exhausted_retry_tests {
    use super::*;
    use crate::config::RiskPolicy;
    use crate::paths::SwarmRoot;
    use crate::protocol::ErrorCode;
    use crate::store::migrations::MIGRATIONS;
    use crate::util::uuid_v4;

    fn setup() -> (Connection, SwarmRoot, std::path::PathBuf) {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        {
            let tx = conn.transaction().unwrap();
            for migration in MIGRATIONS {
                tx.execute_batch(migration.sql).unwrap();
            }
            tx.commit().unwrap();
        }
        let dir = std::env::temp_dir().join(format!(
            "tango-collab-retry-{}-{}",
            std::process::id(),
            uuid_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (conn, SwarmRoot::at(&dir), dir)
    }

    #[test]
    fn task_edit_is_audited_and_refuses_active_writer_or_lease() {
        let (mut conn, root, dir) = setup();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "sw-edit", 3);
        let task = create_task(&tx, &root, "sw-edit", "old", json!({}), 1000);
        let edited = write(&tx, &root, "task.update", json!({
            "taskId":task,"title":"new title","description":"clearer scope","risk":"medium","priority":7,"changedBy":"tui-owner"
        }), 1100).unwrap();
        assert_eq!(edited.0["title"], "new title");
        assert!(edited.1.iter().any(|e| e.kind == "task.updated"));
        let detail = task_detail(&tx, &task);
        assert_eq!(detail["task"]["status"], "ready");
        let second = create_task(&tx, &root, "sw-edit", "dependent", json!({}), 1150);
        write(&tx, &root, "task.update", json!({"taskId":second,"dependsOn":[task]}), 1160).unwrap();
        assert_eq!(task_detail(&tx, &second)["dependencies"], json!([task]));
        let cycle = write(&tx, &root, "task.update", json!({"taskId":task,"dependsOn":[second]}), 1170).unwrap_err();
        assert_eq!(cycle.code, ErrorCode::Conflict, "dependency cycle rejected: {cycle:?}");
        add_member(&tx, &root, "sw-edit", "coder");
        write(&tx, &root, "task.dispatch", json!({"swarmId":"sw-edit"}), 1400).unwrap();
        let leased: String = tx.query_row(
            "SELECT id FROM tasks WHERE swarm_id='sw-edit' AND lease_id IS NOT NULL LIMIT 1",
            [], |r| r.get(0),
        ).unwrap();
        let err = write(&tx, &root, "task.update", json!({"taskId":leased,"title":"racy"}), 1500).unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert_eq!(detail["task"]["title"], "new title");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn define_previews_budget_source_and_finish_preview_lists_real_blockers() {
        let (mut conn, root, dir) = setup();
        let tx = conn.transaction().unwrap();
        let preview = query(&tx, &root, "swarm.define", &json!({"goal":"one sentence delivery"})).unwrap();
        assert_eq!(preview["budgetProposal"]["source"], "templateSuggestion");
        assert_eq!(preview["budgetProposal"]["confirmed"], false);
        assert_eq!(preview["permissionBoundary"]["granted"], false);
        assert!(preview["missingConfirmations"].as_array().unwrap().iter().any(|v| v=="budgetCny"));
        let explicit = query(&tx, &root, "swarm.define", &json!({
            "goal":"one sentence delivery","budgetCny":0,"autonomy":"guarded"
        })).unwrap();
        assert_eq!(explicit["budgetProposal"]["source"], "explicitInput");
        assert_eq!(explicit["budgetProposal"]["unlimitedIfZero"], true);
        assert_eq!(explicit["budgetProposal"]["hardCap"], false);
        seed_swarm(&tx, "sw-preview", 3);
        add_member(&tx, &root, "sw-preview", "coder");
        create_task(&tx, &root, "sw-preview", "work", json!({}), 1000);
        let finish = query(&tx, &root, "swarm.finishPreview", &json!({"swarmId":"sw-preview"})).unwrap();
        assert_eq!(finish["readyToDeliver"], false);
        assert_eq!(finish["incompleteTasks"].as_array().unwrap().len(), 1);
        assert!(!finish["nextActions"].as_array().unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn approval_explains_scope_reason_impact_and_grant_duration() {
        let (mut conn, root, dir) = setup();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "sw-appr", 3);
        let requested = write(&tx, &root, "approval.request", json!({
            "kind":"broker.http","swarmId":"sw-appr",
            "subject":{"url":"https://api.example.com/v1/items"},
            "scope":"https://api.example.com/v1/items only",
            "reason":"read issue status for the task",
            "impact":"GET request to this URL; no other host",
            "grantType":"standing"
        }), 1000).unwrap();
        assert_eq!(requested.1[0].payload["subject"]["decisionBrief"]["scope"], "https://api.example.com/v1/items only");
        assert_eq!(requested.1[0].payload["subject"]["decisionBrief"]["grantType"], "standing");
        let id = requested.0["approvalId"].as_str().unwrap();
        let decided = write(&tx, &root, "approval.decide", json!({
            "approvalId":id,"approved":true,"decidedBy":"user","reason":"verified"
        }), 1100).unwrap();
        assert_eq!(decided.0["grantType"], "standing");
        assert_eq!(decided.1[0].payload["decisionBrief"]["why"], "read issue status for the task");
        assert_eq!(decided.1[0].payload["grantType"], "standing");
        assert!(write(&tx, &root, "approval.request", json!({
            "kind":"broker.http","swarmId":"sw-appr","grantType":"forever"
        }), 1200).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cost_attribution_groups_task_member_model_and_hour() {
        let (mut conn, root, dir) = setup();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "sw-attr", 3);
        let member = add_member(&tx, &root, "sw-attr", "coder");
        tx.execute(
            "INSERT INTO events(event_id,occurred_at_ms,kind,swarm_id,payload_json) VALUES \
             ('e1',3600000,'cost.recorded','sw-attr',?1), \
             ('e2',3700000,'cost.recorded','sw-attr',?2)",
            params![
                json!({"swarmId":"sw-attr","memberId":member,"taskId":"t1","model":"strong","amountCny":1.5}).to_string(),
                json!({"swarmId":"sw-attr","memberId":member,"taskId":"t2","model":"cheap","amountCny":0.5}).to_string()
            ],
        ).unwrap();
        let attr = query(&tx, &root, "cost.attribution", &json!({"swarmId":"sw-attr"})).unwrap();
        assert_eq!(attr["attributedSpentCny"], 2.0);
        assert_eq!(attr["byModel"].as_array().unwrap().len(), 2);
        assert_eq!(attr["byTask"].as_array().unwrap().len(), 2);
        assert_eq!(attr["byMember"].as_array().unwrap().len(), 1);
        assert_eq!(attr["hourlyTrend"][0]["amountCny"], 2.0);
        let check = query(&tx, &root, "resource.cleanupCheck", &json!({"swarmId":"sw-attr"})).unwrap();
        assert_eq!(check["safeToReclaimCleanWorktrees"], true);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn repeated_identical_failures_trip_breaker_before_blind_attempt_exhaustion() {
        let (mut conn, root, dir) = setup();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "sw-break", 5);
        add_member(&tx, &root, "sw-break", "coder");
        let task = create_task(&tx, &root, "sw-break", "finish", json!({}), 2000);
        let mut now = 3000i64;
        for expected in 1..=3 {
            let detail = task_detail(&tx, &task);
            assert_eq!(detail["task"]["attempt"], expected);
            let lease = detail["task"]["leaseId"].as_str().unwrap().to_string();
            let token = detail["leases"].as_array().unwrap().iter().rev()
                .find(|l| l["leaseId"] == lease.as_str()).unwrap()["fencingToken"].as_i64().unwrap();
            let result = write(&tx, &root, "task.fail", json!({
                "leaseId":lease,"fencingToken":token,"reason":"same compile error on main"
            }), now).unwrap();
            now += 10;
            if expected < 3 {
                assert_eq!(result.0["exhausted"], false);
            } else {
                assert_eq!(result.0["exhausted"], true, "breaker stops automatic retry");
                assert!(result.1.iter().any(|e| e.kind == "task.repeated_failure"
                    && e.payload["occurrences"] == 3));
            }
        }
        let paused = task_detail(&tx, &task);
        assert_eq!(paused["task"]["status"], "paused");
        assert_eq!(paused["task"]["attempt"], 3);
        assert_eq!(paused["task"]["maxAttempts"], 3, "no silent extra attempt granted");
        // Explicit retry opens exactly one more attempt without rewriting history.
        let retried = write(&tx, &root, "task.retry", json!({"taskId":task,"reason":"fixed root cause"}), now + 50).unwrap().0;
        assert_eq!(retried["maxAttempts"], 4, "{retried}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cost_alert_is_a_transparent_soft_reminder_not_a_cap() {
        let (mut conn, root, dir) = setup();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "sw-cost", 3);
        write(&tx, &root, "swarm.setBudget", json!({"swarmId":"sw-cost","budgetCny":0}), 900).unwrap();
        write(&tx, &root, "swarm.setCostAlert", json!({
            "swarmId":"sw-cost","alertCny":5,"changedBy":"user"
        }), 1000).unwrap();
        let first = write(&tx, &root, "cost.record", json!({"swarmId":"sw-cost","amountCny":3}), 1100).unwrap();
        assert!(first.1.iter().all(|e| e.kind != "cost.alert"));
        let second = write(&tx, &root, "cost.record", json!({"swarmId":"sw-cost","amountCny":4}), 1200).unwrap();
        let alert = second.1.iter().find(|e| e.kind == "cost.alert").expect("crossing reminder");
        assert_eq!(alert.payload["spentCny"], 7.0);
        assert_eq!(alert.payload["softReminder"], true);
        assert_eq!(alert.payload["paused"], false);
        assert_eq!(alert.payload["budgetUnlimited"], true);
        assert_eq!(query(&tx, &root, "swarm.get", &json!({"swarmId":"sw-cost"})).unwrap()["swarm"]["state"], "running");
        let third = write(&tx, &root, "cost.record", json!({"swarmId":"sw-cost","amountCny":1}), 1300).unwrap();
        assert!(third.1.iter().all(|e| e.kind != "cost.alert"), "same band does not spam reminders");
        assert_eq!(third.0["spentCny"], 8.0, "spending continues, no implicit cap");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn infrastructure_outage_reuses_attempts_and_pauses_explicitly_only_at_cap() {
        let (mut conn, root, dir) = setup();
        let tx = conn.transaction().unwrap();
        let swarm_id = "sw-infra";
        seed_swarm(&tx, swarm_id, 3);
        add_member(&tx, &root, swarm_id, "coder");
        let task = create_task(&tx, &root, swarm_id, "finish work", json!({}), 2000);
        let mut now = 3000i64;
        for failure in 1..=MAX_INFRA_FAILURES + 1 {
            let detail = task_detail(&tx, &task);
            let lease = detail["task"]["leaseId"].as_str().unwrap().to_string();
            let token = detail["leases"].as_array().unwrap().iter()
                .rev().find(|l| l["leaseId"] == lease.as_str()).unwrap()["fencingToken"].as_i64().unwrap();
            let result = write(&tx, &root, "task.infrastructureFailure", json!({
                "leaseId": lease, "fencingToken": token,
                "reasonCode": "model_upstream_unavailable"
            }), now).unwrap().0;
            assert_eq!(result["infrastructureFailures"], failure);
            assert_eq!(result["attemptPreserved"], true);
            let after = task_detail(&tx, &task);
            assert_eq!(after["task"]["attempt"], 0, "normal attempt budget untouched");
            assert_eq!(after["task"]["status"], "paused");
            if failure <= MAX_INFRA_FAILURES {
                assert_eq!(result["autoRetry"], true);
                assert_eq!(tx.query_row("SELECT state FROM swarms WHERE id=?1", [swarm_id], |r| r.get::<_,String>(0)).unwrap(), "running");
                let delay = infra_retry_delay_ms(failure).unwrap();
                let mut events = Vec::new();
                sweep_infrastructure_blocks(&tx, now + delay - 1, &mut events).unwrap();
                assert_eq!(task_detail(&tx, &task)["task"]["status"], "paused", "not before cooldown");
                sweep_infrastructure_blocks(&tx, now + delay, &mut events).unwrap();
                assert!(events.iter().any(|e| e.kind == "task.infrastructure_retrying"));
                let next = task_detail(&tx, &task);
                assert_eq!(next["task"]["status"], "assigned");
                assert_eq!(next["task"]["attempt"], 1);
                now += delay + 10;
            } else {
                assert_eq!(result["autoRetry"], false);
                assert_eq!(result["swarmPaused"], true);
                let swarm = query(&tx, &root, "swarm.get", &json!({"swarmId":swarm_id})).unwrap();
                assert_eq!(swarm["swarm"]["state"], "paused");
                assert_eq!(swarm["swarm"]["pauseReason"], "upstream_unavailable");
                let resumed = write(&tx, &root, "swarm.resume", json!({"swarmId":swarm_id}), now + 1).unwrap().0;
                assert_eq!(resumed["state"], "running");
                let after_resume = task_detail(&tx, &task);
                assert_eq!(after_resume["task"]["status"], "assigned");
                assert_eq!(after_resume["task"]["attempt"], 1, "resume still preserves attempts");
            }
        }
        drop(tx);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn disconnected_project_worker_does_not_consume_remaining_retries() {
        let (mut conn, root, dir) = setup();
        let tx = conn.transaction().unwrap();
        let created = write(&tx, &root, "swarm.create", json!({
            "goal": "test delivery", "templateId": "software-delivery", "projectRoot": dir
        }), 1000).unwrap().0;
        let id = created["swarmId"].as_str().unwrap();
        let member: String = tx.query_row("SELECT id FROM swarm_members WHERE role='implementer'", [], |r| r.get(0)).unwrap();
        let beat = json!({"memberId": member});
        write(&tx, &root, "member.heartbeat", beat.clone(), 1100).unwrap();
        let mut events = Vec::new();
        for now in [32_000, 64_000, 96_000] {
            sweep_expired_leases(&tx, now, &mut events).unwrap();
            schedule_swarm(&tx, id, now, &mut events).unwrap();
        }
        let attempts = || tx.query_row("SELECT count(*) FROM task_attempts", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(attempts(), 1);
        assert_eq!(events.iter().filter(|e| e.kind == "lease.expired").count(), 1);
        write(&tx, &root, "member.heartbeat", beat, 97_000).unwrap();
        assert_eq!(attempts(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn seed_swarm(tx: &Transaction<'_>, swarm_id: &str, max_attempts: i64) {
        tx.execute(
            "INSERT INTO swarms(id,goal,autonomy,state,budget_cny,spent_cny,max_members,max_concurrency,max_attempts,created_at_ms,updated_at_ms) \
             VALUES(?1,'test goal','guarded','running',50,0,16,4,?2,1000,1000)",
            params![swarm_id, max_attempts],
        )
        .unwrap();
    }

    fn write(
        tx: &Transaction<'_>,
        root: &SwarmRoot,
        method: &str,
        params: Value,
        now_ms: i64,
    ) -> Result<(Value, Vec<NewEvent>), RpcError> {
        handle(tx, root, method, &params, now_ms, &RiskPolicy::default())
    }

    fn add_member(tx: &Transaction<'_>, root: &SwarmRoot, swarm_id: &str, name: &str) -> String {
        write(
            tx,
            root,
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": name,
                "capabilities": ["code"],
            }),
            1_000,
        )
        .unwrap()
        .0["memberId"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn create_task(
        tx: &Transaction<'_>,
        root: &SwarmRoot,
        swarm_id: &str,
        title: &str,
        extra: Value,
        now_ms: i64,
    ) -> String {
        let mut params = json!({
            "swarmId": swarm_id,
            "title": title,
            "requiredCapabilities": ["code"],
        });
        if let (Some(target), Some(extra)) = (params.as_object_mut(), extra.as_object()) {
            for (k, v) in extra {
                target.insert(k.clone(), v.clone());
            }
        }
        write(tx, root, "task.create", params, now_ms).unwrap().0["taskId"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn task_detail(tx: &Transaction<'_>, task_id: &str) -> Value {
        get_task(tx, &json!({ "taskId": task_id })).unwrap()
    }

    fn swarm_detail(tx: &Transaction<'_>, swarm_id: &str) -> Value {
        get_swarm(tx, &json!({ "swarmId": swarm_id })).unwrap()
    }

    fn active_lease(detail: &Value) -> (String, i64) {
        let lease = detail["leases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["status"] == "active")
            .expect("active lease");
        (
            lease["leaseId"].as_str().unwrap().to_string(),
            lease["fencingToken"].as_i64().unwrap(),
        )
    }

    #[test]
    fn steer_serializes_ack_exit_and_timeout_without_touching_sibling() {
        for timeout in [false, true] {
            let (mut conn, root, dir) = setup();
            let tx = conn.transaction().unwrap();
            seed_swarm(&tx, "s", 1);
            let member = add_member(&tx, &root, "s", "first");
            let t = create_task(&tx, &root, "s", "one", json!({}), 1100);
            add_member(&tx, &root, "s", "second");
            let sibling = create_task(&tx, &root, "s", "two", json!({}), 1101);
            let other = active_lease(&task_detail(&tx, &sibling));
            let (lease, token) = active_lease(&task_detail(&tx, &t));
            let fence = json!({"leaseId":lease,"fencingToken":token});
            let writer = write(&tx, &root, "worker.writerBegin", json!({"swarmId":"s","taskId":t,"memberId":member,"leaseId":lease,"fencingToken":token}), 1200).unwrap().0;
            let steer = json!({"swarmId":"s","recipientMemberId":member,"taskId":t,"kind":"steer","text":"check edge","idempotencyKey":"one"});
            write(&tx, &root, "message.direct", steer.clone(), 1300).unwrap();
            assert_eq!(write(&tx, &root, "message.direct", steer.clone(), 1301).unwrap().0["duplicate"], true);
            let mut race = steer;
            race["idempotencyKey"] = json!("two");
            assert!(write(&tx, &root, "message.direct", race, 1302).is_err());
            assert_eq!(write(&tx, &root, "lease.renew", fence.clone(), 1400).unwrap().0["pauseRequested"], true);
            assert!(validate_broker_lease(&tx, &fence, "s", &member, Some(&t), 1400).is_err());
            if timeout {
                tx.execute("UPDATE task_leases SET expires_at_ms=1450 WHERE lease_id=?1", [&lease]).unwrap();
                sweep_expired_leases(&tx, 1500, &mut vec![]).unwrap();
            } else {
                write(&tx, &root, "lease.pauseAck", fence.clone(), 1500).unwrap();
            }
            sweep_pending_pauses(&tx, 1600, &mut vec![]).unwrap();
            assert_eq!(task_detail(&tx, &t)["task"]["status"], "paused");
            write(&tx, &root, "worker.writerEnd", json!({"writerId":writer["writerId"]}), 1700).unwrap();
            let after = task_detail(&tx, &t);
            assert_eq!(after["task"]["attempt"], 1);
            assert!(active_lease(&after).1 > token);
            assert!(write(&tx, &root, "lease.renew", fence, 1800).is_err());
            assert_eq!(active_lease(&task_detail(&tx, &sibling)), other);
            let mut body = json!({"messages":[]});
            assert_eq!(direct::inject(&tx, "s", &member, &t, None, &mut body).unwrap().len(), 1);
            assert!(body.to_string().contains("check edge"));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn human_takeover_fences_exit_and_requires_review_or_explicit_handback() {
        for outcome in ["review", "partial", "plan", "abandon"] {
            let (mut conn, root, dir) = setup();
            let tx = conn.transaction().unwrap();
            seed_swarm(&tx, "s", 1);
            let m = add_member(&tx, &root, "s", "first");
            let t = create_task(&tx, &root, "s", "one", json!({}), 1100);
            let p = json!({"swarmId":"s","taskId":t});
            let call = |method: &str, args: Value| crate::reports::write(
                &tx, &root, method, &args, 1200, &RiskPolicy::default(),
            );
            let (lease, token) = active_lease(&task_detail(&tx, &t));
            let writer = json!({"swarmId":"s","memberId":m,"taskId":t,"leaseId":lease,"fencingToken":token});
            let id = call("worker.writerBegin", writer.clone()).unwrap().0["writerId"].clone();
            let path = dir.join("workspaces/s").join(&t).join("1");
            std::fs::create_dir_all(&path).unwrap();
            call("task.pause", p.clone()).unwrap();
            call("lease.pauseAck", json!({"leaseId":lease,"fencingToken":token})).unwrap();
            assert!(call("task.humanTakeover", p.clone()).is_err());
            call("worker.writerEnd", json!({"writerId":id})).unwrap();
            let pack = call("task.humanTakeover", p.clone()).unwrap().0;
            assert_eq!(pack["workspace"], json!(path));
            assert_eq!(pack["version"], 1);
            assert_eq!(task_detail(&tx,&t)["humanHandoff"]["editorArgv"][2], json!(path));
            assert!(call("task.humanTakeover", p.clone()).is_err());
            assert!(call("task.resume", p.clone()).is_err());
            assert!(call("worker.writerBegin", writer).is_err());
            call("task.setBudget", json!({"taskId":t,"budgetCny":5})).unwrap();
            let mut back = json!({"swarmId":"s","taskId":t,"version":1,"outcome":outcome,"note":"next step"});
            assert!(call("task.handback", back.clone()).is_err());
            back["editorClosed"] = json!(true);
            if outcome == "review" {
                assert!(call("task.handback", back.clone()).is_err());
                std::fs::write(path.join("report.md"), "verified report").unwrap();
            }
            call("task.handback", back.clone()).unwrap();
            assert!(call("task.handback", back.clone()).is_err());
            let detail = task_detail(&tx, &t);
            match outcome {
                "review" => {
                    assert_eq!(detail["task"]["status"], "review");
                    assert_eq!(detail["task"]["reviewPassed"], false);
                    let (_, digest) = crate::reports::current_report(&tx, &t).unwrap().unwrap();
                    assert!(call("task.review", json!({"taskId":t,"reviewerMemberId":m,"approved":true})).is_err());
                    let reviewer = call("member.add",json!({"swarmId":"s","role":"reviewer","name":"independent"})).unwrap().0;
                    call("task.review", json!({"taskId":t,"reviewerMemberId":reviewer["memberId"],"approved":true,"evidence":{"digest":digest}})).unwrap();
                    assert_eq!(task_detail(&tx,&t)["task"]["reviewPassed"],true);
                }
                "abandon" => {
                    assert_eq!(detail["task"]["status"], "paused");
                    assert_eq!(call("task.humanTakeover", p.clone()).unwrap().0["version"], 2);
                    assert!(call("task.handback", back).is_err());
                }
                _ => {
                    assert!(active_lease(&detail).1 > token);
                    assert_eq!(detail["task"]["attempt"], 1);
                    let mut body = json!({"messages":[]});
                    direct::inject(&tx, "s", &m, &t, None, &mut body).unwrap();
                    assert!(body.to_string().contains("next step"));
                }
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn owner_pause_holds_until_explicit_resume() {
        let (mut conn, root, dir) = setup();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "s", 1);
        add_member(&tx, &root, "s", "first");
        let t = create_task(&tx, &root, "s", "one", json!({}), 1100);
        let p = json!({"swarmId":"s","taskId":t});
        write(&tx, &root, "task.pause", p.clone(), 1200).unwrap();
        sweep_pending_pauses(&tx, 1300, &mut vec![]).unwrap();
        assert_eq!(task_detail(&tx, &t)["task"]["status"], "paused");
        assert!(task_detail(&tx, &t)["task"]["leaseId"].is_null());
        write(&tx, &root, "task.resume", p, 1400).unwrap();
        assert_eq!(task_detail(&tx, &t)["task"]["status"], "assigned");
        assert_eq!(swarm_state(&tx, "s").unwrap().0, "running");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn fail_active(
        tx: &Transaction<'_>,
        root: &SwarmRoot,
        task_id: &str,
        now_ms: i64,
    ) -> (Value, Vec<NewEvent>) {
        let detail = task_detail(tx, task_id);
        let (lease_id, token) = active_lease(&detail);
        write(
            tx,
            root,
            "task.fail",
            json!({
                "leaseId": lease_id,
                "fencingToken": token,
                "reason": "worker failed",
            }),
            now_ms,
        )
        .unwrap()
    }

    #[test]
    fn exhausted_only_swarm_auto_pauses_with_reason() {
        let (mut conn, root, _dir) = setup();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "sw-1", 1);
        add_member(&tx, &root, "sw-1", "m1");
        let task_a = create_task(
            &tx,
            &root,
            "sw-1",
            "implement",
            json!({"maxAttempts": 1}),
            1_100,
        );
        // A dependent task that can only run after A completes must not keep the Swarm Running.
        let task_b = create_task(
            &tx,
            &root,
            "sw-1",
            "verify",
            json!({"dependsOn": [task_a]}),
            1_150,
        );
        let (failed, events) = fail_active(&tx, &root, &task_a, 1_200);
        assert_eq!(failed["status"], "paused");
        assert_eq!(failed["exhausted"], true);
        // An idle supervised loop must exit so exhaustion can quiesce the swarm.
        tx.execute("UPDATE swarms SET state='running' WHERE id='sw-1'", []).unwrap();
        let idle = worker_assignment(&tx, &root, &json!({"swarmId":"sw-1","memberId":"idle"})).unwrap();
        assert_eq!(idle["stopReason"], "attempts_exhausted");
        tx.execute("UPDATE swarms SET state='paused' WHERE id='sw-1'", []).unwrap();
        assert!(
            events.iter().any(|e| {
                e.kind == "swarm.paused"
                    && e.payload["reason"] == "attempts_exhausted"
                    && e.payload["exhaustedTaskIds"]
                        .as_array()
                        .map(|ids| ids.iter().any(|id| id == task_a.as_str()))
                        .unwrap_or(false)
            }),
            "missing swarm.paused attempt-exhaustion reason: {events:?}"
        );
        let swarm = swarm_detail(&tx, "sw-1");
        assert_eq!(swarm["swarm"]["state"], "paused");
        assert_eq!(swarm["swarm"]["pauseReason"], "attempts_exhausted");
        assert!(swarm["swarm"]["blockedReason"].as_str().is_some());
        assert_eq!(swarm["swarm"]["pauseDetail"]["exhaustedTaskIds"][0], task_a);
        let err = resume_swarm(&tx, &json!({"swarmId":"sw-1"}), 1_300).unwrap_err();
        assert!(err.message.contains("task.retry"));
        assert_eq!(swarm_detail(&tx, "sw-1")["swarm"]["state"], "paused");
        // Tasks and budgets are preserved; only the Swarm state changes.
        let a = task_detail(&tx, &task_a);
        assert_eq!(a["task"]["status"], "paused");
        assert_eq!(a["task"]["attempt"], 1);
        assert_eq!(a["task"]["maxAttempts"], 1);
        let b = task_detail(&tx, &task_b);
        assert_eq!(b["task"]["status"], "pending");
        let budget = budget_status(&tx, &json!({"swarmId": "sw-1"})).unwrap();
        assert_eq!(budget["budgetCny"], 50.0);
        assert_eq!(budget["spentCny"], 0.0);
    }

    #[test]
    fn progressable_work_keeps_swarm_running() {
        let (mut conn, root, _dir) = setup();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "sw-2", 1);
        add_member(&tx, &root, "sw-2", "m1");
        let task_a = create_task(
            &tx,
            &root,
            "sw-2",
            "first",
            json!({"maxAttempts": 1}),
            1_100,
        );
        // Blocked only by capacity, not by an exhausted dependency, so it is still progressable.
        let task_ready = create_task(&tx, &root, "sw-2", "second", json!({}), 1_150);
        let (_, events) = fail_active(&tx, &root, &task_a, 1_200);
        assert!(
            !events.iter().any(|e| e.kind == "swarm.paused"),
            "progressable task must not auto-pause the Swarm: {events:?}"
        );
        assert_eq!(swarm_detail(&tx, "sw-2")["swarm"]["state"], "running");
        assert_ne!(task_detail(&tx, &task_ready)["task"]["status"], "paused");
    }

    #[test]
    fn sweep_pauses_legacy_running_swarm_with_exhausted_tasks() {
        let (mut conn, _root, _dir) = setup();
        let tx = conn.transaction().unwrap();
        tx.execute(
            "INSERT INTO swarms(id,goal,autonomy,state,budget_cny,spent_cny,max_members,max_concurrency,max_attempts,created_at_ms,updated_at_ms) \
             VALUES('sw-legacy','legacy','guarded','running',50,12,16,4,2,1000,1000)",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO tasks(id,swarm_id,title,description,status,risk,attempt,max_attempts,required_capabilities_json,budget_cny,spent_cny,cpu,memory_mb,gpu,created_at_ms,updated_at_ms) \
             VALUES('t-exhausted','sw-legacy','blocked','','paused','low',2,NULL,'[\"code\"]',0,0,1,0,0,1000,1000)",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO tasks(id,swarm_id,title,description,status,risk,attempt,max_attempts,required_capabilities_json,budget_cny,spent_cny,cpu,memory_mb,gpu,created_at_ms,updated_at_ms) \
             VALUES('t-dependent','sw-legacy','waiting','','pending','low',0,3,'[\"code\"]',0,0,1,0,0,1000,1000)",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO task_dependencies(task_id,depends_on_task_id) VALUES('t-dependent','t-exhausted')",
            [],
        )
        .unwrap();
        let mut events = Vec::new();
        sweep_expired_leases(&tx, 2_000, &mut events).unwrap();
        assert!(
            events.iter().any(|e| {
                e.kind == "swarm.paused" && e.payload["reason"] == "attempts_exhausted"
            }),
            "legacy sweep did not pause the exhausted Swarm: {events:?}"
        );
        let swarm = swarm_detail(&tx, "sw-legacy");
        assert_eq!(swarm["swarm"]["state"], "paused");
        assert_eq!(swarm["swarm"]["pauseReason"], "attempts_exhausted");
        assert_eq!(swarm["swarm"]["budgetCny"], 50.0);
        assert_eq!(swarm["swarm"]["spentCny"], 12.0);
        // A second sweep is a no-op and does not duplicate the pause event.
        let mut again = Vec::new();
        sweep_expired_leases(&tx, 2_100, &mut again).unwrap();
        assert!(!again.iter().any(|e| e.kind == "swarm.paused"));
    }

    #[test]
    fn task_retry_grants_one_attempt_preserves_history_fencing_and_budgets() {
        let (mut conn, root, _dir) = setup();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "sw-3", 2);
        let member_id = add_member(&tx, &root, "sw-3", "m1");
        let task_id = create_task(&tx, &root, "sw-3", "flaky", json!({}), 1_100);
        // Keep a second progressable task so the Swarm stays Running for this test.
        let _keepalive = create_task(&tx, &root, "sw-3", "other", json!({}), 1_120);
        fail_active(&tx, &root, &task_id, 1_200);
        fail_active(&tx, &root, &task_id, 1_300);
        let before = task_detail(&tx, &task_id);
        assert_eq!(before["task"]["status"], "paused");
        assert_eq!(before["task"]["attempt"], 2);
        assert_eq!(swarm_detail(&tx, "sw-3")["swarm"]["state"], "running");
        let old_tokens: Vec<i64> = before["leases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["fencingToken"].as_i64().unwrap())
            .collect();
        let old_lease = before["leases"][1]["leaseId"].as_str().unwrap().to_string();
        let old_token = old_tokens[1];
        tx.execute("UPDATE swarms SET spent_cny=4 WHERE id='sw-3'", [])
            .unwrap();
        tx.execute(
            "UPDATE tasks SET budget_cny=10,spent_cny=1 WHERE id=?1",
            params![task_id],
        )
        .unwrap();
        tx.execute(
            "UPDATE swarm_members SET spent_cny=1 WHERE id=?1",
            params![member_id],
        )
        .unwrap();
        let attempts_before: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM task_attempts WHERE task_id=?1",
                params![task_id],
                |r| r.get(0),
            )
            .unwrap();
        let (retried, events) = write(
            &tx,
            &root,
            "task.retry",
            json!({
                "taskId": task_id,
                "changedBy": "user",
                "reason": "operator approved one more try",
            }),
            2_000,
        )
        .unwrap();
        assert_eq!(retried["beforeMaxAttempts"], 2);
        assert_eq!(retried["maxAttempts"], 3);
        assert_eq!(retried["resumed"], true);
        assert_eq!(retried["status"], "assigned");
        assert!(
            events.iter().any(|e| {
                e.kind == "task.retry" && e.payload["reason"] == "operator approved one more try"
            }),
            "missing task.retry audit event: {events:?}"
        );
        let after = task_detail(&tx, &task_id);
        assert_eq!(after["task"]["status"], "assigned");
        assert_eq!(after["task"]["attempt"], 3);
        assert_eq!(after["task"]["maxAttempts"], 3);
        let attempts = after["attempts"].as_array().unwrap();
        assert_eq!(attempts.len() as i64, attempts_before + 1);
        assert_eq!(attempts[0]["attempt"], 1);
        assert_eq!(attempts[0]["result"], "failed");
        assert_eq!(attempts[1]["attempt"], 2);
        assert_eq!(attempts[1]["result"], "failed");
        assert_eq!(attempts[2]["attempt"], 3);
        let (new_lease, new_token) = active_lease(&after);
        assert_ne!(new_lease, old_lease);
        assert!(new_token > *old_tokens.iter().max().unwrap());
        // Old lease/token remains fenced out.
        let stale = write(
            &tx,
            &root,
            "task.progress",
            json!({"leaseId": old_lease, "fencingToken": old_token, "stage": "progress"}),
            2_100,
        )
        .unwrap_err();
        assert_eq!(stale.code, ErrorCode::Conflict);
        // Retrying never mutates budgets or spends.
        let swarm = swarm_detail(&tx, "sw-3");
        assert_eq!(swarm["swarm"]["budgetCny"], 50.0);
        assert_eq!(swarm["swarm"]["spentCny"], 4.0);
        assert_eq!(after["task"]["budgetCny"], 10.0);
        assert_eq!(after["task"]["spentCny"], 1.0);
        let member_row = swarm["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["memberId"] == member_id.as_str())
            .unwrap();
        assert_eq!(member_row["spentCny"], 1.0);
    }

    #[test]
    fn task_retry_resumes_auto_paused_swarm_without_touching_other_tasks() {
        let (mut conn, root, _dir) = setup();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "sw-4", 1);
        add_member(&tx, &root, "sw-4", "m1");
        let task_a = create_task(
            &tx,
            &root,
            "sw-4",
            "retry me",
            json!({"maxAttempts": 1}),
            1_100,
        );
        let task_b = create_task(
            &tx,
            &root,
            "sw-4",
            "dependent",
            json!({"dependsOn": [task_a]}),
            1_120,
        );
        let task_c = create_task(
            &tx,
            &root,
            "sw-4",
            "budget paused",
            json!({"budgetCny": 5}),
            1_140,
        );
        tx.execute(
            "UPDATE tasks SET status='paused',attempt=1,spent_cny=5 WHERE id=?1",
            params![task_c],
        )
        .unwrap();
        let task_d = create_task(
            &tx,
            &root,
            "sw-4",
            "other exhausted",
            json!({"maxAttempts": 1}),
            1_160,
        );
        tx.execute(
            "UPDATE tasks SET status='paused',attempt=1 WHERE id=?1",
            params![task_d],
        )
        .unwrap();
        fail_active(&tx, &root, &task_a, 1_200);
        let paused_swarm = swarm_detail(&tx, "sw-4");
        assert_eq!(paused_swarm["swarm"]["state"], "paused");
        assert_eq!(paused_swarm["swarm"]["pauseReason"], "attempts_exhausted");
        let budget_before = budget_status(&tx, &json!({"swarmId": "sw-4"})).unwrap();
        let old_a = task_detail(&tx, &task_a);
        let old_lease_row = old_a["leases"]
            .as_array()
            .unwrap()
            .iter()
            .max_by_key(|l| l["fencingToken"].as_i64().unwrap())
            .unwrap();
        let old_lease = old_lease_row["leaseId"].as_str().unwrap().to_string();
        let old_token = old_lease_row["fencingToken"].as_i64().unwrap();
        let retried = write(
            &tx,
            &root,
            "task.retry",
            json!({"taskId": task_a, "reason": "resume one task"}),
            2_000,
        )
        .unwrap()
        .0;
        assert_eq!(retried["swarmState"], "running");
        assert_eq!(retried["swarmResumed"], true);
        assert_eq!(retried["resumed"], true);
        let swarm = swarm_detail(&tx, "sw-4");
        assert_eq!(swarm["swarm"]["state"], "running");
        assert!(swarm["swarm"]["pauseReason"].is_null());
        let a = task_detail(&tx, &task_a);
        assert_eq!(a["task"]["status"], "assigned");
        assert_eq!(a["task"]["attempt"], 2);
        assert_eq!(a["task"]["maxAttempts"], 2);
        let (_, new_token) = active_lease(&a);
        assert!(new_token > old_token);
        let stale = write(
            &tx,
            &root,
            "task.progress",
            json!({"leaseId": old_lease, "fencingToken": old_token, "stage": "progress"}),
            2_100,
        )
        .unwrap_err();
        assert_eq!(stale.code, ErrorCode::Conflict);
        // Other tasks are untouched.
        let b = task_detail(&tx, &task_b);
        assert_eq!(b["task"]["status"], "pending");
        let c = task_detail(&tx, &task_c);
        assert_eq!(c["task"]["status"], "paused");
        assert_eq!(c["task"]["attempt"], 1);
        assert_eq!(c["task"]["spentCny"], 5.0);
        assert_eq!(c["task"]["budgetCny"], 5.0);
        let d = task_detail(&tx, &task_d);
        assert_eq!(d["task"]["status"], "paused");
        assert_eq!(d["task"]["attempt"], 1);
        assert_eq!(d["task"]["maxAttempts"], 1);
        let budget_after = budget_status(&tx, &json!({"swarmId": "sw-4"})).unwrap();
        assert_eq!(budget_after["spentCny"], budget_before["spentCny"]);
        assert_eq!(budget_after["budgetCny"], budget_before["budgetCny"]);
    }

    #[test]
    fn resume_paused_swarm_only_requeues_eligible_tasks() {
        let (mut conn, root, _dir) = setup();
        let tx = conn.transaction().unwrap();
        tx.execute(
            "INSERT INTO swarms(id,goal,autonomy,state,budget_cny,spent_cny,max_members,max_concurrency,max_attempts,created_at_ms,updated_at_ms) \
             VALUES('sw-5','manual pause','guarded','paused',50,10,16,4,3,1000,1000)",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO swarm_members(id,swarm_id,role,name,status,capabilities_json,allowed_dirs_json,allowed_tools_json,budget_cny,spent_cny,created_at_ms,updated_at_ms) \
             VALUES('m-5','sw-5','implementer','m1','paused','[\"code\"]','[]','[]',0,0,1000,1000)",
            [],
        )
        .unwrap();
        for (id, status, attempt, max_attempts, budget, spent) in [
            ("t-eligible", "paused", 0, None, 0.0, 0.0),
            ("t-exhausted", "paused", 2, Some(2), 0.0, 0.0),
            ("t-budget", "paused", 1, Some(3), 5.0, 5.0),
        ] {
            tx.execute(
                "INSERT INTO tasks(id,swarm_id,title,description,status,risk,attempt,max_attempts,required_capabilities_json,budget_cny,spent_cny,cpu,memory_mb,gpu,created_at_ms,updated_at_ms) \
                 VALUES(?1,'sw-5',?1,'',?2,'low',?3,?4,'[\"code\"]',?5,?6,1,0,0,1000,1000)",
                params![id, status, attempt, max_attempts, budget, spent],
            )
            .unwrap();
        }
        let resumed_events = write(
            &tx,
            &root,
            "swarm.resume",
            json!({"swarmId": "sw-5"}),
            2_000,
        )
        .unwrap()
        .1;
        assert!(
            !resumed_events.iter().any(|e| {
                matches!(
                    e.kind.as_str(),
                    "task.attempts_exhausted" | "task.budget_exhausted"
                )
            }),
            "resume must not re-dispatch or re-pause unrelated paused tasks: {resumed_events:?}"
        );
        assert_eq!(swarm_detail(&tx, "sw-5")["swarm"]["state"], "running");
        let eligible = task_detail(&tx, "t-eligible");
        assert_eq!(eligible["task"]["status"], "assigned");
        let exhausted = task_detail(&tx, "t-exhausted");
        assert_eq!(exhausted["task"]["status"], "paused");
        assert_eq!(exhausted["task"]["attempt"], 2);
        assert_eq!(exhausted["task"]["maxAttempts"], 2);
        assert_eq!(exhausted["task"]["updatedAtMs"], 1000);
        let budget = task_detail(&tx, "t-budget");
        assert_eq!(budget["task"]["status"], "paused");
        assert_eq!(budget["task"]["attempt"], 1);
        assert_eq!(budget["task"]["spentCny"], 5.0);
        assert_eq!(budget["task"]["budgetCny"], 5.0);
        assert_eq!(budget["task"]["updatedAtMs"], 1000);
        let swarm = swarm_detail(&tx, "sw-5");
        assert_eq!(swarm["swarm"]["spentCny"], 10.0);
        assert_eq!(swarm["swarm"]["budgetCny"], 50.0);
    }

    #[test]
    fn task_retry_checks_safety_preconditions_before_mutating() {
        let (mut conn, root, _dir) = setup();
        let tx = conn.transaction().unwrap();
        seed_swarm(&tx, "sw-6", 1);
        let member_id = add_member(&tx, &root, "sw-6", "m1");
        let task_a = create_task(
            &tx,
            &root,
            "sw-6",
            "retry target",
            json!({"maxAttempts": 1}),
            1_100,
        );
        fail_active(&tx, &root, &task_a, 1_200);
        assert_eq!(swarm_detail(&tx, "sw-6")["swarm"]["state"], "paused");

        // Unknown task.
        let missing = write(
            &tx,
            &root,
            "task.retry",
            json!({"taskId": "t-missing"}),
            1_300,
        )
        .unwrap_err();
        assert_eq!(missing.code, ErrorCode::NotFound);

        // A registered writer blocks resuming the paused Swarm; the retry fails closed without
        // changing the attempt cap or Swarm state.
        tx.execute(
            "INSERT INTO task_writers(writer_id,swarm_id,member_id,task_id,kind,created_at_ms) \
             VALUES('w-1','sw-6',?1,?2,'review',1000)",
            params![member_id, task_a],
        )
        .unwrap();
        let blocked =
            write(&tx, &root, "task.retry", json!({"taskId": task_a}), 1_350).unwrap_err();
        assert_eq!(blocked.code, ErrorCode::Conflict);
        let unchanged = task_detail(&tx, &task_a);
        assert_eq!(unchanged["task"]["maxAttempts"], 1);
        assert_eq!(unchanged["task"]["status"], "paused");
        assert_eq!(swarm_detail(&tx, "sw-6")["swarm"]["state"], "paused");
        tx.execute("DELETE FROM task_writers WHERE writer_id='w-1'", [])
            .unwrap();

        // Without the writer the retry succeeds and schedules the task.
        write(&tx, &root, "task.retry", json!({"taskId": task_a}), 1_400).unwrap();
        // Task is now active; another retry is rejected as not paused/exhausted.
        let active = write(&tx, &root, "task.retry", json!({"taskId": task_a}), 1_450).unwrap_err();
        assert_eq!(active.code, ErrorCode::Conflict);

        // Terminal Swarm rejects retries.
        tx.execute("UPDATE swarms SET state='cancelled' WHERE id='sw-6'", [])
            .unwrap();
        tx.execute(
            "UPDATE task_leases SET status='revoked' WHERE task_id=?1 AND status='active'",
            params![task_a],
        )
        .unwrap();
        tx.execute(
            "UPDATE tasks SET status='paused',attempt=2,assignee_member_id=NULL,lease_id=NULL WHERE id=?1",
            params![task_a],
        )
        .unwrap();
        let cancelled =
            write(&tx, &root, "task.retry", json!({"taskId": task_a}), 1_500).unwrap_err();
        assert_eq!(cancelled.code, ErrorCode::Conflict);
    }

    #[test]
    fn task_retry_on_manually_paused_swarm_waits_for_explicit_resume() {
        let (mut conn, root, _dir) = setup();
        let tx = conn.transaction().unwrap();
        tx.execute(
            "INSERT INTO swarms(id,goal,autonomy,state,budget_cny,spent_cny,max_members,max_concurrency,max_attempts,created_at_ms,updated_at_ms) \
             VALUES('sw-7','paused manually','guarded','paused',50,0,16,4,1,1000,1000)",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO swarm_members(id,swarm_id,role,name,status,capabilities_json,allowed_dirs_json,allowed_tools_json,budget_cny,spent_cny,created_at_ms,updated_at_ms) \
             VALUES('m-7','sw-7','implementer','m1','paused','[\"code\"]','[]','[]',0,0,1000,1000)",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO tasks(id,swarm_id,title,description,status,risk,attempt,max_attempts,required_capabilities_json,budget_cny,spent_cny,cpu,memory_mb,gpu,created_at_ms,updated_at_ms) \
             VALUES('t-paused','sw-7','exhausted','','paused','low',1,NULL,'[\"code\"]',0,0,1,0,0,1000,1000)",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO tasks(id,swarm_id,title,description,status,risk,attempt,max_attempts,required_capabilities_json,budget_cny,spent_cny,cpu,memory_mb,gpu,created_at_ms,updated_at_ms) \
             VALUES('t-budget-paused','sw-7','budget','','paused','low',1,3,'[\"code\"]',5,5,1,0,0,1000,1000)",
            [],
        )
        .unwrap();
        // A paused task that has not exhausted attempts is not retryable.
        let not_exhausted = write(
            &tx,
            &root,
            "task.retry",
            json!({"taskId": "t-budget-paused"}),
            1_100,
        )
        .unwrap_err();
        assert_eq!(not_exhausted.code, ErrorCode::Conflict);
        let prepared = write(
            &tx,
            &root,
            "task.retry",
            json!({"taskId": "t-paused", "reason": "prepare one retry"}),
            1_200,
        )
        .unwrap()
        .0;
        assert_eq!(prepared["resumed"], false);
        assert_eq!(prepared["requiresSwarmResume"], true);
        assert_eq!(prepared["swarmState"], "paused");
        let paused = task_detail(&tx, "t-paused");
        assert_eq!(paused["task"]["status"], "paused");
        assert_eq!(paused["task"]["maxAttempts"], 2);
        let resumed = write(
            &tx,
            &root,
            "swarm.resume",
            json!({"swarmId": "sw-7"}),
            1_300,
        )
        .unwrap()
        .0;
        assert_eq!(resumed["state"], "running");
        let assigned = task_detail(&tx, "t-paused");
        assert_eq!(assigned["task"]["status"], "assigned");
        assert_eq!(assigned["task"]["attempt"], 2);
        let still_paused = task_detail(&tx, "t-budget-paused");
        assert_eq!(still_paused["task"]["status"], "paused");
        assert_eq!(still_paused["task"]["spentCny"], 5.0);
    }
}
