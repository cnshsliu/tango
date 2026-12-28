//! Structured, evidence-referenced retrospectives generated automatically for completed Swarms.
//!
//! A retrospective reports facts (tasks, attempts, acceptance/deliverable evidence, cost, model
//! statistics) without inventing member rankings or causal claims. Optimization-flavored
//! recommendations are only emitted when the run's own evidence is sufficient. Raw message
//! payloads, secret references and permission grants never enter a retrospective; project
//! isolation is carried by the project-scope digest rather than the raw path. Per-role
//! `roleComparability` records the task capability shapes each role attempted so downstream
//! profile optimization can refuse to compare runs that did different kinds of work.

use std::path::PathBuf;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::paths::SwarmRoot;

const RETRO_SCHEMA_VERSION: i64 = 1;

pub fn retro_dir(root: &SwarmRoot) -> PathBuf {
    root.path().join("retrospectives")
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn doc_path(root: &SwarmRoot, id: &str) -> PathBuf {
    retro_dir(root).join(format!("{id}.json"))
}

fn write_doc(root: &SwarmRoot, id: &str, doc: &Value) -> Result<(), String> {
    let dir = retro_dir(root);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let _ = crate::paths::restrict_root_permissions(&dir);
    let path = doc_path(root, id);
    let tmp = path.with_extension(format!("json.tmp-{}", crate::util::uuid_v4()));
    let bytes = serde_json::to_vec_pretty(doc).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    let _ = crate::paths::restrict_file_permissions(&tmp, 0o600);
    std::fs::rename(&tmp, &path).map_err(|e| format!("replace {}: {e}", path.display()))?;
    Ok(())
}

pub fn list_documents(root: &SwarmRoot) -> Result<Vec<Value>, String> {
    let dir = retro_dir(root);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| format!("scan retrospectives: {e}"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();
    let mut docs = Vec::new();
    for path in files {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(doc) = serde_json::from_str::<Value>(&text) {
                docs.push(doc);
            }
        }
    }
    Ok(docs)
}

pub fn read_document(root: &SwarmRoot, id: &str) -> Result<Value, String> {
    if !valid_id(id) {
        return Err("invalid retrospective id".into());
    }
    let path = doc_path(root, id);
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("retrospective {id} not found: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("invalid retrospective {id}: {e}"))
}

fn round(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// Canonical capability-shape signature: the sorted, de-duplicated capability list of a task,
/// serialized deterministically so the same task mix yields the same signature across runs.
fn parse_caps_signature(raw: &str) -> String {
    let caps: Vec<String> = serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .map(|items| {
            items
                .into_iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut caps = caps;
    caps.sort();
    caps.dedup();
    serde_json::to_string(&caps).unwrap_or_else(|_| raw.to_string())
}

/// Builds the structured retrospective document from an archive plus authoritative cost/model
/// facts from the database. `team_id` links the run to a long-term team profile when present.
pub fn build_retrospective(
    conn: &Connection,
    archive: &Value,
    team_id: Option<&str>,
    now_ms: i64,
) -> Result<Value, String> {
    let swarm_id = archive["sourceSwarmId"]
        .as_str()
        .or_else(|| archive["archiveId"].as_str())
        .ok_or_else(|| "archive has no swarm id".to_string())?;
    let tasks = archive["tasks"].as_array().cloned().unwrap_or_default();
    let members = archive["members"].as_array().cloned().unwrap_or_default();
    let deliverables = archive["deliverables"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let acceptance_states = archive["acceptanceStates"]
        .as_array()
        .cloned()
        .unwrap_or_default();

    let tasks_total = tasks.len() as i64;
    let tasks_completed = tasks.iter().filter(|t| t["status"] == "completed").count() as i64;
    let tasks_failed = tasks
        .iter()
        .filter(|t| matches!(t["status"].as_str(), Some("failed" | "paused")))
        .count() as i64;
    let tasks_cancelled = tasks.iter().filter(|t| t["status"] == "cancelled").count() as i64;
    let attempts_sum: i64 = tasks
        .iter()
        .filter(|t| t["status"] == "completed")
        .map(|t| t["attempt"].as_i64().unwrap_or(0).max(1))
        .sum();
    let first_pass: i64 = tasks
        .iter()
        .filter(|t| t["status"] == "completed")
        .filter(|t| t["attempt"].as_i64().unwrap_or(1) <= 1)
        .count() as i64;
    let rework_count: i64 = tasks
        .iter()
        .filter(|t| t["attempt"].as_i64().unwrap_or(0) > 1 || t["status"] == "rework")
        .count() as i64;
    let average_attempts = if tasks_completed > 0 {
        round(attempts_sum as f64 / tasks_completed as f64)
    } else {
        0.0
    };
    let first_pass_rate = if tasks_completed > 0 {
        round(first_pass as f64 / tasks_completed as f64)
    } else {
        0.0
    };

    let acceptance_total = acceptance_states.len() as i64;
    let acceptance_satisfied = acceptance_states
        .iter()
        .filter(|s| s["status"] == "satisfied")
        .count() as i64;
    let acceptance_failed = acceptance_states
        .iter()
        .filter(|s| s["status"] == "failed")
        .count() as i64;
    let acceptance_pending = acceptance_states
        .iter()
        .filter(|s| s["status"] == "pending")
        .count() as i64;

    let spent_cny: f64 = conn
        .query_row(
            "SELECT spent_cny FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .unwrap_or(0.0);
    let mut cost_by_kind = serde_json::Map::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT kind,COALESCE(SUM(amount),0) FROM resource_usage \
                 WHERE swarm_id=?1 GROUP BY kind ORDER BY kind",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![swarm_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        for (kind, amount) in rows {
            cost_by_kind.insert(kind, json!(round(amount)));
        }
    }

    // Model observations come from the authoritative attempt log (never inferred from labels).
    let mut model_stats = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT COALESCE(m.role,'unknown') role, COALESCE(ta.model,'unspecified') model, \
                        COUNT(*) attempts, \
                        COUNT(DISTINCT CASE WHEN t.status='completed' THEN ta.task_id END) completed_tasks, \
                        SUM(CASE WHEN ta.attempt=1 AND t.status='completed' AND t.attempt=1 THEN 1 ELSE 0 END) first_completed \
                 FROM task_attempts ta \
                 JOIN tasks t ON t.id=ta.task_id \
                 LEFT JOIN swarm_members m ON m.id=ta.member_id \
                 WHERE t.swarm_id=?1 \
                 GROUP BY COALESCE(m.role,'unknown'), COALESCE(ta.model,'unspecified') \
                 ORDER BY role, model",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![swarm_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        for (role, model, attempts, completed_tasks, first_completed) in rows {
            model_stats.push(json!({
                "role": role,
                "model": model,
                "attempts": attempts,
                "completedTasks": completed_tasks,
                "firstAttemptCompletions": first_completed,
            }));
        }
    }

    // Per-member raw contribution facts (explicitly not a ranking).
    let mut attempt_by_member: std::collections::HashMap<String, (i64, i64, i64)> =
        std::collections::HashMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT ta.member_id, COUNT(*), \
                        COUNT(DISTINCT CASE WHEN t.status='completed' THEN ta.task_id END), \
                        SUM(CASE WHEN ta.attempt=1 AND t.status='completed' AND t.attempt=1 THEN 1 ELSE 0 END) \
                 FROM task_attempts ta JOIN tasks t ON t.id=ta.task_id \
                 WHERE t.swarm_id=?1 AND ta.member_id IS NOT NULL \
                 GROUP BY ta.member_id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![swarm_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ),
                ))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        for (member_id, stats) in rows {
            attempt_by_member.insert(member_id, stats);
        }
    }
    let contributions: Vec<Value> = members
        .iter()
        .map(|member| {
            let member_id = member["memberId"].as_str().unwrap_or("");
            let (attempts, completed, first) = attempt_by_member
                .get(member_id)
                .cloned()
                .unwrap_or((0, 0, 0));
            let delivered = deliverables
                .iter()
                .filter(|d| d["memberId"].as_str() == Some(member_id))
                .count() as i64;
            json!({
                "memberId": member_id,
                "role": member["role"],
                "name": member["name"],
                "model": member.get("model").cloned().unwrap_or(Value::Null),
                "attempts": attempts,
                "tasksCompleted": completed,
                "firstAttemptCompletions": first,
                "deliverables": delivered,
                "note": "raw counts only; not a member ranking",
            })
        })
        .collect();

    // Per-role task-shape comparability: the distinct required-capability signatures of the
    // tasks each role actually attempted. Cross-run model comparisons are only valid when
    // this shape set matches across evidence-sufficient runs (enforced by the profile
    // optimizer); runs written by older schemas simply lack the field and are treated as
    // incomparable.
    let mut role_shapes: std::collections::BTreeMap<String, std::collections::BTreeMap<String, i64>> =
        std::collections::BTreeMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT COALESCE(m.role,'unknown') role, t.required_capabilities_json, COUNT(*) \
                 FROM task_attempts ta \
                 JOIN tasks t ON t.id=ta.task_id \
                 LEFT JOIN swarm_members m ON m.id=ta.member_id \
                 WHERE t.swarm_id=?1 \
                 GROUP BY role, t.required_capabilities_json ORDER BY role",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![swarm_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        for (role, caps_raw, attempts) in rows {
            let caps = parse_caps_signature(&caps_raw);
            role_shapes
                .entry(role)
                .or_default()
                .entry(caps)
                .and_modify(|n| *n += attempts)
                .or_insert(attempts);
        }
    }
    let role_comparability: Vec<Value> = role_shapes
        .iter()
        .map(|(role, shapes)| {
            let entries: Vec<Value> = shapes
                .iter()
                .map(|(signature, attempts)| {
                    json!({
                        "capabilities": serde_json::from_str::<Value>(signature)
                            .unwrap_or(json!([])),
                        "attempts": attempts,
                    })
                })
                .collect();
            json!({
                "role": role,
                "shapes": entries,
                "distinctShapes": shapes.len(),
            })
        })
        .collect();

    let created_at = archive["swarm"]["createdAtMs"].as_i64().unwrap_or(now_ms);
    let completed_at = archive["swarm"]["updatedAtMs"].as_i64().unwrap_or(now_ms);
    let duration_ms = (completed_at - created_at).max(0);

    let evidence_sufficiency =
        if tasks_completed == 0 || acceptance_satisfied == 0 || acceptance_failed > 0 {
            "insufficient"
        } else if tasks_completed < 2 || deliverables.is_empty() {
            "limited"
        } else {
            "sufficient"
        };
    let confidence = if evidence_sufficiency == "sufficient" {
        "medium"
    } else {
        "low"
    };
    let uncertain = evidence_sufficiency != "sufficient"
        || acceptance_pending > 0
        || tasks_failed > 0
        || (tasks_total > 0 && tasks_completed < tasks_total && tasks_cancelled == 0);

    let mut recommendations = Vec::new();
    // Retry/reassignment advice only from evidence-sufficient runs: with thin or ambiguous
    // evidence the run is marked uncertain instead of producing an optimization suggestion.
    if evidence_sufficiency == "sufficient" && (average_attempts > 1.05 || rework_count > 0) {
        recommendations.push(json!({
            "kind": "retry_preference",
            "text": "consider assigning retries to a fresh capable member when available",
            "basis": {
                "averageAttempts": average_attempts,
                "reworkCount": rework_count,
                "evidenceSufficiency": evidence_sufficiency,
            },
            "appliedAutomatically": false,
        }));
    }
    if acceptance_failed > 0 || acceptance_pending > 0 {
        recommendations.push(json!({
            "kind": "acceptance_clarification",
            "text": "clarify or re-verify unmet acceptance criteria before treating the outcome as successful",
            "basis": {
                "failed": acceptance_failed,
                "pending": acceptance_pending,
                "evidenceSufficiency": evidence_sufficiency,
            },
            "appliedAutomatically": false,
        }));
    }
    if deliverables.is_empty() {
        recommendations.push(json!({
            "kind": "evidence_capture",
            "text": "capture verifiable deliverables/tests; a completed status without evidence is not reproducible",
            "basis": {
                "deliverables": 0,
                "evidenceSufficiency": evidence_sufficiency,
            },
            "appliedAutomatically": false,
        }));
    }

    Ok(json!({
        "schemaVersion": RETRO_SCHEMA_VERSION,
        "retrospectiveId": swarm_id,
        "swarmId": swarm_id,
        "teamId": team_id,
        "projectScopeHash": archive.get("projectScopeHash").cloned().unwrap_or(Value::Null),
        "goal": archive["swarm"]["goal"],
        "goalVersion": archive["swarm"]["goalVersion"],
        "generatedAtMs": now_ms,
        "outcome": {
            "state": archive["swarm"]["state"],
            "durationMs": duration_ms,
            "acceptance": {
                "total": acceptance_total,
                "satisfied": acceptance_satisfied,
                "failed": acceptance_failed,
                "pending": acceptance_pending,
            },
            "deliverables": deliverables.len(),
        },
        "metrics": {
            "tasksTotal": tasks_total,
            "tasksCompleted": tasks_completed,
            "tasksFailed": tasks_failed,
            "tasksCancelled": tasks_cancelled,
            "reworkCount": rework_count,
            "averageAttempts": average_attempts,
            "firstPassRate": first_pass_rate,
            "spentCny": round(spent_cny),
            "costByKind": Value::Object(cost_by_kind),
            "durationMs": duration_ms,
            "confidence": confidence,
            "uncertain": uncertain,
            "causalClaim": "none",
        },
        "evidenceSufficiency": evidence_sufficiency,
        "confidence": confidence,
        "uncertain": uncertain,
        "canInferCausality": false,
        "contributionRanking": Value::Null,
        "contributions": contributions,
        "modelStats": model_stats,
        "roleComparability": role_comparability,
        "evidence": {
            "acceptanceStates": acceptance_states,
            "deliverables": deliverables.iter().map(|d| json!({
                "deliverableId": d["deliverableId"],
                "taskId": d["taskId"],
                "memberId": d["memberId"],
                "kind": d["kind"],
                "digest": d["digest"],
                "refUri": d["refUri"],
                "summary": d["summary"],
                "evidence": d["evidence"],
            })).collect::<Vec<_>>(),
        },
        "recommendations": recommendations,
        "notes": [
            "single-run facts are observational; repeated-run comparisons avoid causal claims",
            "member contributions are raw counts, not a ranking; incomparable tasks are not compared",
            "raw message payloads, credentials and permission grants are excluded",
        ],
    }))
}

pub struct ArchiveRecord {
    pub retrospective: Value,
    pub events: Vec<(String, Value)>,
}

/// Generates + persists the retrospective for a freshly archived Swarm and feeds linked team
/// profiles. Profile failures are reported as an event instead of losing the retrospective.
pub fn record_after_archive(
    root: &SwarmRoot,
    conn: &Connection,
    archive: &Value,
    now_ms: i64,
) -> Result<ArchiveRecord, String> {
    let swarm_id = archive["sourceSwarmId"]
        .as_str()
        .or_else(|| archive["archiveId"].as_str())
        .ok_or_else(|| "archive has no swarm id".to_string())?;
    let team_id: Option<String> = conn
        .query_row(
            "SELECT team_id FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .flatten();
    let retrospective = build_retrospective(conn, archive, team_id.as_deref(), now_ms)?;
    write_doc(root, swarm_id, &retrospective)?;
    let mut events = Vec::new();
    match crate::profiles::apply_retrospective(root, &retrospective, now_ms) {
        Ok(profile_events) => events.extend(profile_events),
        Err(error) => events.push((
            "profile.optimization_failed".into(),
            json!({
                "teamId": team_id,
                "swarmId": swarm_id,
                "error": error,
                "atMs": now_ms,
            }),
        )),
    }
    Ok(ArchiveRecord {
        retrospective,
        events,
    })
}

pub fn list_summaries(root: &SwarmRoot) -> Result<Vec<Value>, String> {
    let docs = list_documents(root)?;
    Ok(docs
        .into_iter()
        .map(|doc| {
            json!({
                "retrospectiveId": doc["retrospectiveId"],
                "swarmId": doc["swarmId"],
                "teamId": doc["teamId"],
                "goal": doc["goal"],
                "generatedAtMs": doc["generatedAtMs"],
                "confidence": doc["confidence"],
                "evidenceSufficiency": doc["evidenceSufficiency"],
                "tasksCompleted": doc["metrics"]["tasksCompleted"],
                "averageAttempts": doc["metrics"]["averageAttempts"],
                "firstPassRate": doc["metrics"]["firstPassRate"],
                "spentCny": doc["metrics"]["spentCny"],
                "schemaVersion": doc["schemaVersion"],
            })
        })
        .collect())
}
