//! Phase 1 M2 engineering delivery: isolated Git worktrees, serial integration
//! queue and conflict feedback into task rework.

use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};

use crate::events::NewEvent;
use crate::protocol::{ErrorCode, RpcError};
use crate::paths::SwarmRoot;

pub fn is_read_method(method: &str) -> bool {
    matches!(method, "integration.list" | "worktree.list")
}

pub fn is_write_method(method: &str) -> bool {
    matches!(
        method,
        "worktree.create"
            | "integration.enqueue"
            | "integration.process"
            | "integration.retry"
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
    RpcError::new(ErrorCode::Internal, format!("delivery error: {error}"))
}

fn obj(params: &Value) -> Result<&serde_json::Map<String, Value>, RpcError> {
    params
        .as_object()
        .ok_or_else(|| invalid("params must be an object"))
}

fn req_str<'a>(
    object: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Result<&'a str, RpcError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid(format!("{key} must be a non-empty string")))
}

fn opt_str<'a>(object: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn abs_root(root: &SwarmRoot) -> Result<PathBuf, RpcError> {
    let path = root.path();
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .map_err(internal)
    }
}

pub(crate) fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .arg("-c")
        .arg("user.name=tango-swarm")
        .arg("-c")
        .arg("user.email=tango-swarm@local")
        .args(args)
        .output()
        .map_err(|e| format!("run git: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Err(format!(
            "git {:?} failed: {}{}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

fn ensure_private_dir(path: &Path) -> Result<(), RpcError> {
    std::fs::create_dir_all(path).map_err(internal)?;
    let _ = crate::paths::restrict_root_permissions(path);
    Ok(())
}

fn task_context(
    tx: &Transaction<'_>,
    task_id: &str,
) -> Result<(String, String, Option<String>, Option<String>), RpcError> {
    tx.query_row(
        "SELECT t.swarm_id, s.state, t.branch, t.worktree_path \
         FROM tasks t JOIN swarms s ON s.id=t.swarm_id WHERE t.id=?1",
        params![task_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .optional()
    .map_err(internal)?
    .ok_or_else(|| not_found("task not found"))
}

fn swarm_project(
    tx: &Transaction<'_>,
    swarm_id: &str,
) -> Result<(Option<String>, Option<String>, Option<String>, String), RpcError> {
    tx.query_row(
        "SELECT project_root,base_ref,integration_branch,state FROM swarms WHERE id=?1",
        params![swarm_id],
        |r| {
            let branch: Option<String> = r.get(2)?;
            Ok((
                r.get(0)?,
                r.get(1)?,
                branch.clone(),
                branch.unwrap_or_else(|| format!("swarm/{swarm_id}/integration")),
            ))
        },
    )
    .optional()
    .map_err(internal)?
    .ok_or_else(|| not_found("swarm not found"))
}

fn create_worktree(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let task_id = req_str(object, "taskId")?;
    let (swarm_id, state, existing_branch, existing_path) = task_context(tx, task_id)?;
    if !matches!(state.as_str(), "running" | "created" | "paused") {
        return Err(conflict(format!("swarm is {state}")));
    }
    if existing_branch.is_some() || existing_path.is_some() {
        return Err(conflict("task already has a worktree/branch"));
    }
    let (project_root, base_ref, _stored_branch, integration_branch) =
        swarm_project(tx, &swarm_id)?;
    let repo = match opt_str(object, "projectRoot") {
        Some(value) => PathBuf::from(value),
        None => project_root
            .map(PathBuf::from)
            .ok_or_else(|| invalid("swarm has no projectRoot; pass projectRoot"))?,
    };
    if !repo.is_dir() {
        return Err(not_found("project root directory not found"));
    }
    let inside = git(&repo, &["rev-parse", "--is-inside-work-tree"])
        .map_err(|e| invalid(format!("projectRoot is not a git worktree: {e}")))?;
    if inside != "true" {
        return Err(invalid("projectRoot is not a git worktree"));
    }
    let explicit_base = opt_str(object, "baseRef").map(str::to_string);
    let base = if let Some(explicit) = explicit_base {
        explicit
    } else {
        // A dependent task must see the integrated work of its predecessors: when the swarm's
        // integration branch exists, branch new dependent worktrees from it.
        let has_dependencies: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM task_dependencies WHERE task_id=?1",
                params![task_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        let integration_ref = format!("refs/heads/{integration_branch}");
        if has_dependencies > 0
            && git(&repo, &["rev-parse", "--verify", &format!("{integration_ref}^{{commit}}")])
                .is_ok()
        {
            integration_branch.clone()
        } else {
            base_ref.unwrap_or_else(|| "HEAD".to_string())
        }
    };
    git(
        &repo,
        &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
    )
    .map_err(|e| invalid(format!("base ref {base:?} is not valid: {e}")))?;

    let branch = format!("swarm/{swarm_id}/{task_id}");
    let relative_path = format!("worktrees/{swarm_id}/{task_id}");
    let absolute_path = abs_root(root)?.join(&relative_path);
    if let Some(parent) = absolute_path.parent() {
        ensure_private_dir(parent)?;
    }
    if absolute_path.exists() {
        return Err(conflict("worktree path already exists"));
    }
    let path_text = absolute_path
        .to_str()
        .ok_or_else(|| invalid("worktree path is not valid UTF-8"))?;
    git(&repo, &["worktree", "add", "-b", &branch, path_text, &base])
        .map_err(|e| conflict(format!("git worktree add failed: {e}")))?;
    tx.execute(
        "UPDATE tasks SET branch=?1, worktree_path=?2, updated_at_ms=?3 WHERE id=?4",
        params![branch, relative_path, now_ms, task_id],
    )
    .map_err(internal)?;
    let events = vec![NewEvent::new(
        "worktree.created",
        json!({
            "swarmId": swarm_id,
            "taskId": task_id,
            "branch": branch,
            "worktreePath": relative_path,
            "baseRef": base,
        }),
    )];
    Ok((
        json!({
            "taskId": task_id,
            "branch": branch,
            "worktreePath": relative_path,
            "absolutePath": absolute_path.display().to_string(),
            "baseRef": base,
        }),
        events,
    ))
}

fn enqueue(
    tx: &Transaction<'_>,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let task_id = req_str(object, "taskId")?;
    let (swarm_id, _state, branch, _path) = task_context(tx, task_id)?;
    let status: String = tx
        .query_row(
            "SELECT status FROM tasks WHERE id=?1",
            params![task_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if status != "completed" {
        return Err(conflict("only completed tasks can enter the integration queue"));
    }
    let branch = branch.ok_or_else(|| conflict("task has no branch/worktree"))?;
    let existing: Option<i64> = tx
        .query_row(
            "SELECT id FROM integration_queue WHERE task_id=?1 AND branch=?2 AND status IN ('queued','integrating')",
            params![task_id, branch],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    if let Some(id) = existing {
        return Ok((json!({ "queueId": id, "duplicate": true }), Vec::new()));
    }
    let queue_id: i64 = tx
        .query_row(
            "INSERT INTO integration_queue(swarm_id,task_id,branch,status,created_at_ms,updated_at_ms) \
             VALUES(?1,?2,?3,'queued',?4,?4) RETURNING id",
            params![swarm_id, task_id, branch, now_ms],
            |r| r.get(0),
        )
        .map_err(internal)?;
    let events = vec![NewEvent::new(
        "integration.queued",
        json!({ "swarmId": swarm_id, "taskId": task_id, "queueId": queue_id, "branch": branch }),
    )];
    Ok((json!({ "queueId": queue_id, "taskId": task_id, "branch": branch }), events))
}

fn integration_worktree(
    repo: &Path,
    root: &SwarmRoot,
    swarm_id: &str,
    integration_branch: &str,
    base_ref: Option<&str>,
) -> Result<PathBuf, RpcError> {
    let relative = format!("worktrees/{swarm_id}/integration");
    let path = abs_root(root)?.join(&relative);
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let branch_exists = git(
        repo,
        &["rev-parse", "--verify", &format!("refs/heads/{integration_branch}")],
    )
    .is_ok();
    if path.exists() {
        // Reuse an existing integration worktree if it is registered.
        if git(&path, &["rev-parse", "--is-inside-work-tree"]).is_ok() {
            return Ok(path);
        }
    }
    let path_text = path
        .to_str()
        .ok_or_else(|| invalid("integration path is not valid UTF-8"))?;
    if branch_exists {
        git(repo, &["worktree", "add", path_text, integration_branch]).map_err(|e| {
            conflict(format!("cannot create integration worktree: {e}"))
        })?;
    } else {
        let base = match base_ref {
            Some(value) if !value.is_empty() => value.to_string(),
            _ => git(repo, &["rev-parse", "--abbrev-ref", "HEAD"])
                .map_err(|e| conflict(format!("cannot resolve base branch: {e}")))?,
        };
        git(
            repo,
            &["worktree", "add", "-b", integration_branch, path_text, &base],
        )
        .map_err(|e| conflict(format!("cannot create integration branch: {e}")))?;
    }
    Ok(path)
}

fn process_integration(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let object = obj(params)?;
    let swarm_id = req_str(object, "swarmId")?;
    let (project_root, base_ref, _stored_branch, integration_branch) =
        swarm_project(tx, &swarm_id)?;
    let repo = PathBuf::from(
        project_root.ok_or_else(|| invalid("swarm has no projectRoot for integration"))?,
    );
    if !repo.is_dir() {
        return Err(not_found("project root directory not found"));
    }
    let entries: Vec<(i64, String, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id,task_id,branch FROM integration_queue \
                 WHERE swarm_id=?1 AND status='queued' ORDER BY id ASC",
            )
            .map_err(internal)?;
        let rows = stmt
            .query_map(params![swarm_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows
    };
    if entries.is_empty() {
        return Ok((json!({ "swarmId": swarm_id, "processed": 0, "results": [] }), Vec::new()));
    }
    let integration_path = integration_worktree(
        &repo,
        root,
        &swarm_id,
        &integration_branch,
        base_ref.as_deref(),
    )?;
    let mut events = Vec::new();
    let mut results = Vec::new();
    for (queue_id, task_id, branch) in entries {
        tx.execute(
            "UPDATE integration_queue SET status='integrating', updated_at_ms=?1 WHERE id=?2",
            params![now_ms, queue_id],
        )
        .map_err(internal)?;
        let merge = git(
            &integration_path,
            &["merge", "--no-ff", "--no-edit", &branch],
        );
        match merge {
            Ok(_) => {
                let commit = git(&integration_path, &["rev-parse", "HEAD"]).unwrap_or_default();
                tx.execute(
                    "UPDATE integration_queue SET status='merged', detail=?1, updated_at_ms=?2 WHERE id=?3",
                    params![commit, now_ms, queue_id],
                )
                .map_err(internal)?;
                events.push(NewEvent::new(
                    "integration.merged",
                    json!({
                        "swarmId": swarm_id,
                        "taskId": task_id,
                        "queueId": queue_id,
                        "branch": branch,
                        "integrationBranch": integration_branch,
                        "commit": commit,
                    }),
                ));
                results.push(json!({
                    "queueId": queue_id,
                    "taskId": task_id,
                    "status": "merged",
                    "commit": commit,
                }));
                // Integration may unblock dependent tasks whose predecessors were waiting for
                // their branches to land on the integration branch.
                crate::collab::schedule_swarm(tx, &swarm_id, now_ms, &mut events)?;
                crate::collab::check_swarm_completion(tx, &swarm_id, now_ms, &mut events)
                    .map_err(internal)?;
            }
            Err(error) => {
                let _ = git(&integration_path, &["merge", "--abort"]);
                tx.execute(
                    "UPDATE integration_queue SET status='conflict', detail=?1, updated_at_ms=?2 WHERE id=?3",
                    params![error, now_ms, queue_id],
                )
                .map_err(internal)?;
                // Return the task to rework, keeping its branch/worktree so the
                // responsible worker can repair the conflict.
                let had_lease: Option<String> = tx
                    .query_row(
                        "SELECT lease_id FROM tasks WHERE id=?1",
                        params![task_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(internal)?
                    .flatten();
                let _ = had_lease;
                tx.execute(
                    "UPDATE tasks SET status='rework', assignee_member_id=NULL, lease_id=NULL, \
                     review_passed=0, updated_at_ms=?1 WHERE id=?2",
                    params![now_ms, task_id],
                )
                .map_err(internal)?;
                events.push(NewEvent::new(
                    "integration.conflict",
                    json!({
                        "swarmId": swarm_id,
                        "taskId": task_id,
                        "queueId": queue_id,
                        "branch": branch,
                        "detail": error,
                    }),
                ));
                events.push(NewEvent::new(
                    "task.rework_required",
                    json!({
                        "swarmId": swarm_id,
                        "taskId": task_id,
                        "reason": "integration conflict",
                        "detail": error,
                    }),
                ));
                crate::collab::invalidate_task_acceptance(
                    tx,
                    &swarm_id,
                    &task_id,
                    "integration_conflict",
                    now_ms,
                    &mut events,
                )
                .map_err(internal)?;
                crate::collab::schedule_swarm(tx, &swarm_id, now_ms, &mut events)?;
                results.push(json!({
                    "queueId": queue_id,
                    "taskId": task_id,
                    "status": "conflict",
                }));
            }
        }
    }
    Ok((
        json!({
            "swarmId": swarm_id,
            "integrationBranch": integration_branch,
            "processed": results.len(),
            "results": results,
        }),
        events,
    ))
}

pub fn handle(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    method: &str,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    match method {
        "worktree.create" => create_worktree(tx, root, params, now_ms),
        "integration.enqueue" => enqueue(tx, params, now_ms),
        "integration.process" => process_integration(tx, root, params, now_ms),
        "integration.retry" => {
            let object = obj(params)?;
            let queue_id = object
                .get("queueId")
                .and_then(Value::as_i64)
                .ok_or_else(|| invalid("queueId must be an integer"))?;
            let updated = tx
                .execute(
                    "UPDATE integration_queue SET status='queued', detail=NULL, updated_at_ms=?1 \
                     WHERE id=?2 AND status IN ('conflict','failed')",
                    params![now_ms, queue_id],
                )
                .map_err(internal)?;
            if updated == 0 {
                return Err(conflict("queue entry is not retryable"));
            }
            Ok((json!({ "queueId": queue_id, "status": "queued" }), Vec::new()))
        }
        _ => Err(not_found(format!("method not found: {method}"))),
    }
}

pub fn query(conn: &Connection, method: &str, params: &Value) -> Result<Value, RpcError> {
    match method {
        "integration.list" => {
            let object = obj(params)?;
            let swarm_id = req_str(object, "swarmId")?;
            let mut stmt = conn
                .prepare(
                    "SELECT id,task_id,branch,status,detail,created_at_ms,updated_at_ms \
                     FROM integration_queue WHERE swarm_id=?1 ORDER BY id ASC",
                )
                .map_err(internal)?;
            let rows = stmt
                .query_map(params![swarm_id], |r| {
                    Ok(json!({
                        "queueId": r.get::<_, i64>(0)?,
                        "taskId": r.get::<_, String>(1)?,
                        "branch": r.get::<_, String>(2)?,
                        "status": r.get::<_, String>(3)?,
                        "detail": r.get::<_, Option<String>>(4)?,
                        "createdAtMs": r.get::<_, i64>(5)?,
                        "updatedAtMs": r.get::<_, i64>(6)?,
                    }))
                })
                .map_err(internal)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(internal)?;
            Ok(json!({ "swarmId": swarm_id, "queue": rows }))
        }
        "worktree.list" => {
            let object = obj(params)?;
            let swarm_id = req_str(object, "swarmId")?;
            let mut stmt = conn
                .prepare(
                    "SELECT id,title,branch,worktree_path,status FROM tasks \
                     WHERE swarm_id=?1 AND branch IS NOT NULL ORDER BY created_at_ms",
                )
                .map_err(internal)?;
            let rows = stmt
                .query_map(params![swarm_id], |r| {
                    Ok(json!({
                        "taskId": r.get::<_, String>(0)?,
                        "title": r.get::<_, String>(1)?,
                        "branch": r.get::<_, String>(2)?,
                        "worktreePath": r.get::<_, Option<String>>(3)?,
                        "status": r.get::<_, String>(4)?,
                    }))
                })
                .map_err(internal)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(internal)?;
            Ok(json!({ "swarmId": swarm_id, "worktrees": rows }))
        }
        _ => Err(not_found(format!("method not found: {method}"))),
    }
}
