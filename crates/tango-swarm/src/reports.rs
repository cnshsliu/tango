//! Runtime-owned report publication. Never accept a path for the runtime to open.
use crate::config::RiskPolicy;
use crate::events::NewEvent;
use crate::objects::{sha256_hex, ObjectStore};
use crate::paths::SwarmRoot;
use crate::protocol::{ErrorCode, RpcError};
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::{json, Value};

fn internal(err: impl std::fmt::Display) -> RpcError {
    RpcError::new(ErrorCode::Internal, format!("report storage: {err}"))
}

// The domain handler validates the member session, task, lease and fence before any
// bytes hit disk. A rejected write rolls back all metadata and event records together.
pub(crate) fn write(
    tx: &Transaction<'_>,
    root: &SwarmRoot,
    method: &str,
    args: &Value,
    now: i64,
    policy: &RiskPolicy,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let nested = method == "agent.call" && args["action"] == "deliverable_add";
    let request = if nested { &args["params"] } else { args };
    let store = ObjectStore::new(root);
    if nested || method == "deliverable.add" {
        if request["refUri"].as_str().is_some_and(|uri| uri.starts_with("cas:sha256:"))
            && request.get("reportText").is_none() {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                "research report deliverables require runtime-owned reportText",
            ));
        }
    }
    if (nested || method == "deliverable.add") && request.get("reportText").is_some() {
        let text = request["reportText"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 256 * 1024)
            .ok_or_else(|| {
                RpcError::invalid_request("reportText must be nonblank UTF-8, at most 256 KiB")
            })?;
        if request["leaseId"]
            .as_str()
            .is_none_or(|v| v.trim().is_empty())
            || !request["fencingToken"].is_i64()
        {
            return Err(RpcError::invalid_request(
                "report publication requires leaseId and fencingToken",
            ));
        }
        let digest = sha256_hex(text.as_bytes());
        if !request["digest"].is_null() && request["digest"] != digest {
            return Err(RpcError::invalid_request("report digest mismatch"));
        }
        let mut normalized = args.clone();
        let p = if nested {
            &mut normalized["params"]
        } else {
            &mut normalized
        };
        p["kind"] = json!("report");
        p["digest"] = json!(digest);
        p["refUri"] = json!(format!("cas:sha256:{digest}"));
        let (mut value, mut events) =
            crate::collab::handle(tx, root, method, &normalized, now, policy)?;
        let id = events
            .iter()
            .find(|e| e.kind == "deliverable.added")
            .and_then(|e| e.payload["deliverableId"].as_str())
            .ok_or_else(|| internal("missing deliverable identity"))?
            .to_owned();
        let (_, size) = store.put_bytes(text.as_bytes()).map_err(internal)?;
        tx.execute(
            "INSERT OR IGNORE INTO objects(digest,size,created_at_ms) VALUES(?1,?2,?3)",
            params![digest, size, now],
        )
        .map_err(internal)?;
        tx.execute("DELETE FROM object_refs WHERE owner_kind='deliverable' AND owner_id=?1 AND role='content'", [&id]).map_err(internal)?;
        tx.execute("INSERT INTO object_refs(owner_kind,owner_id,role,digest,created_at_ms)
                    SELECT 'deliverable',d.id,'report:'||t.attempt,?2,?3 FROM deliverables d
                    JOIN tasks t ON t.id=d.task_id WHERE d.id=?1",params![id,digest,now]).map_err(internal)?;
        events.push(NewEvent::new("object.put",json!({"digest":digest,"size":size,"ownerKind":"deliverable","ownerId":id,"role":"content","taskId":request["taskId"]})));
        value["digest"] = json!(digest);
        return Ok((value, events));
    }
    let (value, events) = crate::collab::handle(tx, root, method, args, now, policy)?;
    for event in &events {
        let tasks = match event.kind.as_str() {
            "task.quality_gates" | "task.reviewed" => vec![event.payload["taskId"]
                .as_str()
                .unwrap_or_default()
                .to_owned()],
            "swarm.completed" => {
                let mut stmt = tx
                    .prepare("SELECT id FROM tasks WHERE swarm_id=?1 AND status='completed'")
                    .map_err(internal)?;
                let rows = stmt
                    .query_map(
                        [event.payload["swarmId"].as_str().unwrap_or_default()],
                        |r| r.get::<_, String>(0),
                    )
                    .map_err(internal)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(internal)?
            }
            _ => continue,
        };
        for task in tasks {
            let digest: Option<String> = tx.query_row("SELECT digest FROM deliverables WHERE task_id=?1 AND kind='report' AND ref_uri LIKE 'cas:sha256:%' ORDER BY created_at_ms DESC,rowid DESC LIMIT 1",[task],|r| r.get(0)).optional().map_err(internal)?;
            if let Some(digest) = digest {
                store.read_verified(&digest).map_err(|_| {
                    RpcError::new(ErrorCode::Conflict, "stored report is missing or changed")
                })?;
            }
        }
    }
    Ok((value, events))
}
