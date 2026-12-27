//! Swarm archives and reusable long-term team profiles.
//!
//! Archives are written automatically after a Swarm completes. Both archives and team profiles
//! deliberately exclude permission grants (`allowedDirs`/`allowedTools`), credentials/secret
//! references, raw message payloads and budget limits; reusing a team creates fresh members with
//! empty grants and zero budget so each new Swarm re-authorizes from current policy.

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::paths::SwarmRoot;

const ARCHIVE_SCHEMA_VERSION: i64 = 1;
const TEAM_SCHEMA_VERSION: i64 = 1;

/// Stable hash for project isolation of team profiles: the raw project path never enters teams
/// or retrospective documents, only this digest (absent when the swarm had no project root).
pub fn project_scope_hash(project_root: Option<&str>) -> Option<String> {
    use sha2::{Digest, Sha256};
    project_root
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|path| crate::paths::hex(&Sha256::digest(path.as_bytes())))
}

pub fn write_team(root: &SwarmRoot, team_id: &str, value: &Value) -> Result<(), String> {
    if !safe_id(team_id) {
        return Err("invalid team id".into());
    }
    write_json_private(&teams_dir(root), &team_path(root, team_id), value)
}

pub fn archives_dir(root: &SwarmRoot) -> PathBuf {
    root.path().join("archives")
}

pub fn teams_dir(root: &SwarmRoot) -> PathBuf {
    root.path().join("teams")
}

pub fn archive_path(root: &SwarmRoot, archive_id: &str) -> PathBuf {
    archives_dir(root).join(format!("{archive_id}.json"))
}

pub fn team_path(root: &SwarmRoot, team_id: &str) -> PathBuf {
    teams_dir(root).join(format!("{team_id}.json"))
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn write_json_private(dir: &Path, path: &Path, value: &Value) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let _ = crate::paths::restrict_root_permissions(dir);
    let tmp = path.with_extension(format!("json.tmp-{}", crate::util::uuid_v4()));
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    let _ = crate::paths::restrict_file_permissions(&tmp, 0o600);
    std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))?;
    Ok(())
}

pub fn write_archive(root: &SwarmRoot, archive_id: &str, value: &Value) -> Result<(), String> {
    if !safe_id(archive_id) {
        return Err("invalid archive id".into());
    }
    write_json_private(&archives_dir(root), &archive_path(root, archive_id), value)
}

fn archive_integrity(root: &SwarmRoot, doc: &Value) -> Value {
    let mut missing = Vec::new();
    for deliverable in doc["deliverables"].as_array().into_iter().flatten() {
        if let Some(digest) = deliverable["digest"]
            .as_str()
            .filter(|digest| crate::objects::is_valid_digest(digest))
        {
            let path = crate::objects::cas_path(&root.objects_dir(), digest);
            if !path.is_file() && !missing.iter().any(|existing| existing == digest) {
                missing.push(digest.to_string());
            }
        }
    }
    let degraded = !missing.is_empty();
    json!({
        "degraded": degraded,
        "missingObjectDigests": missing,
        "note": if degraded {
            "archived evidence references objects that are missing; prior verification results are historical and do not certify current artifacts"
        } else {
            "all archived object digests are present"
        },
    })
}

/// Collects every object digest referenced by remaining archive and team JSON
/// documents as `(owner_kind, owner_id, digest)` so GC never deletes contents
/// that a historical archive/team still needs (including legacy documents that
/// predate explicit `object_refs` registration).
pub fn collect_referenced_object_digests(root: &SwarmRoot) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |kind: &str, id: &str, digest: &str| {
        if crate::objects::is_valid_digest(digest)
            && seen.insert((kind.to_string(), id.to_string(), digest.to_string()))
        {
            out.push((kind.to_string(), id.to_string(), digest.to_string()));
        }
    };
    let scan_dir = |dir: PathBuf, kind: &str, path_in_doc: &[&str], out_push: &mut dyn FnMut(&str, &str)| {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(doc) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let id = doc["archiveId"]
                .as_str()
                .or_else(|| doc["teamId"].as_str())
                .map(str::to_string)
                .or_else(|| path.file_stem().and_then(|n| n.to_str()).map(str::to_string));
            let Some(id) = id else { continue };
            let mut node = &doc;
            for key in path_in_doc {
                node = &node[*key];
            }
            if let Some(rows) = node.as_array() {
                for row in rows {
                    if let Some(digest) = row["digest"].as_str() {
                        out_push(&id, digest);
                    }
                }
            }
            let _ = kind;
        }
    };
    // Archives: deliverables[].digest
    scan_dir(archives_dir(root), "archive", &["deliverables"], &mut |id, digest| {
        push("archive", id, digest);
    });
    // Teams: experience.deliverables[].digest (and their profile references if present)
    scan_dir(teams_dir(root), "team", &["experience", "deliverables"], &mut |id, digest| {
        push("team", id, digest);
    });
    out
}

pub fn read_archive(root: &SwarmRoot, archive_id: &str) -> Result<Value, String> {
    if !safe_id(archive_id) {
        return Err("invalid archive id".into());
    }
    let text = std::fs::read_to_string(archive_path(root, archive_id))
        .map_err(|e| format!("archive {archive_id} not found: {e}"))?;
    let mut doc: Value =
        serde_json::from_str(&text).map_err(|e| format!("invalid archive {archive_id}: {e}"))?;
    let integrity = archive_integrity(root, &doc);
    if let Some(object) = doc.as_object_mut() {
        object.insert("integrity".into(), integrity);
    }
    Ok(doc)
}

pub fn list_archives(root: &SwarmRoot) -> Result<Vec<Value>, String> {
    let dir = archives_dir(root);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| format!("scan archives: {e}"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for path in files {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(_) => continue,
        };
        let doc: Value = match serde_json::from_str(&text) {
            Ok(doc) => doc,
            Err(_) => continue,
        };
        let task_count = doc["tasks"].as_array().map(|a| a.len()).unwrap_or(0);
        let deliverables = doc["deliverables"].as_array().map(|a| a.len()).unwrap_or(0);
        let satisfied = doc["acceptanceStates"]
            .as_array()
            .map(|rows| rows.iter().filter(|r| r["status"] == "satisfied").count())
            .unwrap_or(0);
        let criteria = doc["acceptanceStates"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0);
        out.push(json!({
            "archiveId": doc["archiveId"],
            "sourceSwarmId": doc["sourceSwarmId"],
            "archivedAtMs": doc["archivedAtMs"],
            "goal": doc["swarm"]["goal"],
            "finalState": doc["swarm"]["state"],
            "taskCount": task_count,
            "deliverableCount": deliverables,
            "satisfiedCriteria": satisfied,
            "criteriaCount": criteria,
            "schemaVersion": doc["schemaVersion"],
            "integrity": archive_integrity(root, &doc),
        }));
    }
    Ok(out)
}

pub fn remove_archive(root: &SwarmRoot, archive_id: &str) -> Result<(), String> {
    if !safe_id(archive_id) {
        return Err("invalid archive id".into());
    }
    let path = archive_path(root, archive_id);
    if !path.exists() {
        return Err(format!("archive {archive_id} not found"));
    }
    std::fs::remove_file(path).map_err(|e| format!("remove archive: {e}"))
}

fn list_rows(
    conn: &Connection,
    sql: &str,
    args: &[&dyn rusqlite::ToSql],
    mapper: impl Fn(&rusqlite::Row<'_>) -> rusqlite::Result<Value>,
) -> Result<Vec<Value>, String> {
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(args, mapper)
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

fn parse_json(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or(Value::Null)
}

fn initial_profile(team_id: &str, archive: &Value, roles: &[Value], now_ms: i64) -> Value {
    let require_independent_review = roles.iter().any(|role| {
        role["capabilities"]
            .as_array()
            .map(|caps| caps.iter().any(|c| c == "review"))
            .unwrap_or(false)
    });
    let config = json!({
        "roles": roles,
        "topology": archive["swarm"]["topology"],
        "assignmentPreferences": {
            "retryStrategy": "same_member",
            "preferredRolesByCapability": {},
        },
        "modelPreferences": {},
        "verification": {
            "requireIndependentReview": require_independent_review,
        },
    });
    json!({
        "currentVersion": 1,
        "pinnedVersion": Value::Null,
        "autoOptimize": true,
        "pendingSuggestion": Value::Null,
        "evaluations": [],
        "versions": [{
            "version": 1,
            "createdAtMs": now_ms,
            "source": "promoted",
            "basis": {
                "reason": "initial team profile promoted from a completed Swarm",
                "sourceSwarmId": archive["sourceSwarmId"],
                "teamId": team_id,
            },
            "impactPrediction": "baseline profile; no behavior change predicted",
            "evaluationWindow": { "runs": 2, "completedRuns": 0 },
            "rollbackVersion": Value::Null,
            "config": config,
            "metrics": Value::Null,
        }],
    })
}

pub fn build_archive(conn: &Connection, swarm_id: &str) -> Result<Value, String> {
    let swarm = conn
        .query_row(
            "SELECT id,goal,goal_version,acceptance_json,autonomy,topology,template_id,template_version,\
             state,integration_branch,created_at_ms,updated_at_ms,project_root FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| {
                Ok(json!({
                    "swarmId": r.get::<_, String>(0)?,
                    "goal": r.get::<_, String>(1)?,
                    "goalVersion": r.get::<_, i64>(2)?,
                    "acceptance": parse_json(&r.get::<_, String>(3)?),
                    "autonomy": r.get::<_, String>(4)?,
                    "topology": r.get::<_, String>(5)?,
                    "templateId": r.get::<_, Option<String>>(6)?,
                    "templateVersion": r.get::<_, Option<i64>>(7)?,
                    "state": r.get::<_, String>(8)?,
                    "integrationBranch": r.get::<_, Option<String>>(9)?,
                    "createdAtMs": r.get::<_, i64>(10)?,
                    "updatedAtMs": r.get::<_, i64>(11)?,
                    "projectScopeHash": project_scope_hash(r.get::<_, Option<String>>(12)?.as_deref()),
                }))
            },
        )
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "swarm not found".to_string())?;
    let members = list_rows(
        conn,
        "SELECT id,role,kind,name,capabilities_json,status,model FROM swarm_members \
         WHERE swarm_id=?1 ORDER BY created_at_ms, id",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "memberId": r.get::<_, String>(0)?,
                "role": r.get::<_, String>(1)?,
                "kind": r.get::<_, String>(2)?,
                "name": r.get::<_, String>(3)?,
                "capabilities": parse_json(&r.get::<_, String>(4)?),
                "finalStatus": r.get::<_, String>(5)?,
                "model": r.get::<_, Option<String>>(6)?,
            }))
        },
    )?;
    let tasks = list_rows(
        conn,
        "SELECT id,title,description,status,priority,risk,assignee_member_id,attempt,review_passed,\
         reviewed_by,acceptance_json,required_capabilities_json,branch,created_at_ms,updated_at_ms \
         FROM tasks WHERE swarm_id=?1 ORDER BY created_at_ms, id",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "taskId": r.get::<_, String>(0)?,
                "title": r.get::<_, String>(1)?,
                "description": r.get::<_, String>(2)?,
                "status": r.get::<_, String>(3)?,
                "priority": r.get::<_, i64>(4)?,
                "risk": r.get::<_, String>(5)?,
                "assigneeMemberId": r.get::<_, Option<String>>(6)?,
                "attempt": r.get::<_, i64>(7)?,
                "reviewPassed": r.get::<_, i64>(8)? != 0,
                "reviewedBy": r.get::<_, Option<String>>(9)?,
                "acceptance": parse_json(&r.get::<_, String>(10)?),
                "requiredCapabilities": parse_json(&r.get::<_, String>(11)?),
                "branch": r.get::<_, Option<String>>(12)?,
                "createdAtMs": r.get::<_, i64>(13)?,
                "updatedAtMs": r.get::<_, i64>(14)?,
            }))
        },
    )?;
    let acceptance_states = list_rows(
        conn,
        "SELECT criterion_id,status,evidence_json,updated_by,updated_at_ms FROM acceptance_states \
         WHERE swarm_id=?1 ORDER BY criterion_id",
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
        conn,
        "SELECT id,task_id,member_id,kind,digest,ref_uri,summary,evidence_json,created_at_ms \
         FROM deliverables WHERE swarm_id=?1 ORDER BY created_at_ms, id",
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
    let integration = list_rows(
        conn,
        "SELECT id,task_id,branch,status,detail,created_at_ms,updated_at_ms FROM integration_queue \
         WHERE swarm_id=?1 ORDER BY id",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "queueId": r.get::<_, i64>(0)?,
                "taskId": r.get::<_, String>(1)?,
                "branch": r.get::<_, String>(2)?,
                "status": r.get::<_, String>(3)?,
                "detail": r.get::<_, Option<String>>(4)?,
                "createdAtMs": r.get::<_, i64>(5)?,
                "updatedAtMs": r.get::<_, i64>(6)?,
            }))
        },
    )?;
    let approvals = list_rows(
        conn,
        "SELECT id,kind,status,requested_by,decided_by,reason,created_at_ms,decided_at_ms \
         FROM approvals WHERE swarm_id=?1 ORDER BY created_at_ms, id",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "approvalId": r.get::<_, String>(0)?,
                "kind": r.get::<_, String>(1)?,
                "status": r.get::<_, String>(2)?,
                "requestedBy": r.get::<_, Option<String>>(3)?,
                "decidedBy": r.get::<_, Option<String>>(4)?,
                "reason": r.get::<_, Option<String>>(5)?,
                "createdAtMs": r.get::<_, i64>(6)?,
                "decidedAtMs": r.get::<_, Option<i64>>(7)?,
            }))
        },
    )?;
    let handoffs = list_rows(
        conn,
        "SELECT id,task_id,version,from_member_id,to_member_id,acknowledged_at_ms,created_at_ms \
         FROM handoff_packages WHERE swarm_id=?1 ORDER BY created_at_ms, id",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "handoffId": r.get::<_, String>(0)?,
                "taskId": r.get::<_, String>(1)?,
                "version": r.get::<_, i64>(2)?,
                "fromMemberId": r.get::<_, Option<String>>(3)?,
                "toMemberId": r.get::<_, Option<String>>(4)?,
                "acknowledgedAtMs": r.get::<_, Option<i64>>(5)?,
                "createdAtMs": r.get::<_, i64>(6)?,
            }))
        },
    )?;
    let actions = list_rows(
        conn,
        "SELECT id,task_id,actor,action_kind,risk,state,approval_id,compensation_for,created_at_ms,updated_at_ms \
         FROM action_ledger WHERE swarm_id=?1 ORDER BY created_at_ms, id",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "actionId": r.get::<_, String>(0)?,
                "taskId": r.get::<_, Option<String>>(1)?,
                "actor": r.get::<_, String>(2)?,
                "actionKind": r.get::<_, String>(3)?,
                "risk": r.get::<_, String>(4)?,
                "state": r.get::<_, String>(5)?,
                "approvalId": r.get::<_, Option<String>>(6)?,
                "compensationFor": r.get::<_, Option<String>>(7)?,
                "createdAtMs": r.get::<_, i64>(8)?,
                "updatedAtMs": r.get::<_, i64>(9)?,
            }))
        },
    )?;
    let decisions = list_rows(
        conn,
        "SELECT seq,event_id,occurred_at_ms,kind,actor_json,task_id,payload_json FROM events \
         WHERE swarm_id=?1 AND kind IN ('approval.decided','proposal.decided','proposal.accepted',\
           'proposal.rejected','proposal.merged','dispute.opened','dispute.decided',\
           'swarm.goal_updated','handoff.acknowledged') ORDER BY seq",
        &[&swarm_id],
        |r| {
            Ok(json!({
                "seq": r.get::<_, i64>(0)?,
                "eventId": r.get::<_, String>(1)?,
                "occurredAtMs": r.get::<_, i64>(2)?,
                "kind": r.get::<_, String>(3)?,
                "actor": parse_json(&r.get::<_, String>(4)?),
                "taskId": r.get::<_, Option<String>>(5)?,
                "payload": parse_json(&r.get::<_, String>(6)?),
            }))
        },
    )?;
    let scope_hash = swarm["projectScopeHash"].clone();
    Ok(json!({
        "schemaVersion": ARCHIVE_SCHEMA_VERSION,
        "archiveId": swarm_id,
        "sourceSwarmId": swarm_id,
        "archivedAtMs": crate::util::now_ms(),
        "swarm": swarm,
        "projectScopeHash": scope_hash,
        "members": members,
        "tasks": tasks,
        "acceptanceStates": acceptance_states,
        "deliverables": deliverables,
        "integration": integration,
        "approvals": approvals,
        "handoffs": handoffs,
        "actions": actions,
        "decisions": decisions,
    }))
}

pub fn promote_team(
    conn: &Connection,
    root: &SwarmRoot,
    swarm_id: &str,
    name: Option<&str>,
    now_ms: i64,
) -> Result<Value, String> {
    let archive = build_archive(conn, swarm_id)?;
    let state = archive["swarm"]["state"].as_str().unwrap_or("");
    if state != "completed" {
        return Err(format!(
            "swarm must be completed before promoting a team (is {state})"
        ));
    }
    let team_id = format!("team-{}", crate::util::uuid_v4());
    let roles: Vec<Value> = archive["members"]
        .as_array()
        .map(|members| {
            members
                .iter()
                .map(|m| {
                    json!({
                        "role": m["role"],
                        "name": m["name"],
                        "capabilities": m["capabilities"],
                        "model": m.get("model").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let deliverables: Vec<Value> = archive["deliverables"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|d| {
                    json!({
                        "taskId": d["taskId"],
                        "kind": d["kind"],
                        "summary": d["summary"],
                        "refUri": d["refUri"],
                        "digest": d["digest"],
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let team = json!({
        "schemaVersion": TEAM_SCHEMA_VERSION,
        "teamId": team_id,
        "name": name.unwrap_or_else(|| archive["swarm"]["goal"].as_str().unwrap_or("Reusable team")),
        "createdAtMs": now_ms,
        "sourceSwarmId": swarm_id,
        "projectScopeHash": archive["projectScopeHash"],
        "roles": roles,
        "experience": {
            "goal": archive["swarm"]["goal"],
            "goalVersion": archive["swarm"]["goalVersion"],
            "acceptance": archive["swarm"]["acceptance"],
            "acceptanceStates": archive["acceptanceStates"],
            "deliverables": deliverables,
        },
        "profile": initial_profile(&team_id, &archive, &roles, now_ms),
    });
    write_json_private(&teams_dir(root), &team_path(root, &team_id), &team)?;
    Ok(team)
}

pub fn read_team(root: &SwarmRoot, team_id: &str) -> Result<Value, String> {
    if !safe_id(team_id) {
        return Err("invalid team id".into());
    }
    let text = std::fs::read_to_string(team_path(root, team_id))
        .map_err(|e| format!("team {team_id} not found: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("invalid team {team_id}: {e}"))
}

pub fn list_teams(root: &SwarmRoot) -> Result<Vec<Value>, String> {
    let dir = teams_dir(root);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| format!("scan teams: {e}"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for path in files {
        let doc: Value = match std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
        {
            Some(doc) => doc,
            None => continue,
        };
        out.push(json!({
            "teamId": doc["teamId"],
            "name": doc["name"],
            "createdAtMs": doc["createdAtMs"],
            "sourceSwarmId": doc["sourceSwarmId"],
            "roleCount": doc["roles"].as_array().map(|a| a.len()).unwrap_or(0),
            "schemaVersion": doc["schemaVersion"],
        }));
    }
    Ok(out)
}

pub fn delete_team(root: &SwarmRoot, team_id: &str) -> Result<(), String> {
    if !safe_id(team_id) {
        return Err("invalid team id".into());
    }
    let path = team_path(root, team_id);
    if !path.exists() {
        return Err(format!("team {team_id} not found"));
    }
    std::fs::remove_file(path).map_err(|e| format!("remove team: {e}"))
}
