//! Append-only event records and insertion helper.

use rusqlite::{params, Transaction};

use crate::store::StoreError;
use crate::util::uuid_v4;

/// The principal that caused an event. Only non-secret identity is persisted.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Actor {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl Actor {
    pub fn runtime() -> Self {
        Self {
            kind: "runtime".into(),
            id: None,
        }
    }
}

/// An event to append inside a write transaction.
#[derive(Debug, Clone)]
pub struct NewEvent {
    pub kind: String,
    pub payload: serde_json::Value,
    pub swarm_id: Option<String>,
    pub task_id: Option<String>,
}

impl NewEvent {
    pub fn new(kind: impl Into<String>, payload: serde_json::Value) -> Self {
        Self {
            kind: kind.into(),
            payload,
            swarm_id: None,
            task_id: None,
        }
    }
}

/// A committed event as read back from the store.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventRecord {
    pub seq: u64,
    pub event_id: String,
    pub occurred_at_ms: i64,
    pub kind: String,
    pub payload: serde_json::Value,
}

/// Inserts one event using the caller's transaction and returns its sequence.
pub fn insert_event(
    tx: &Transaction<'_>,
    actor: &Actor,
    now_ms: i64,
    ev: &NewEvent,
) -> Result<u64, StoreError> {
    insert_event_with_id(tx, actor, now_ms, ev).map(|(seq, _)| seq)
}

/// Inserts one event and returns both its sequence and generated event id.
/// Used by the store transaction helper to hand committed records to the
/// Engine for post-commit broadcast.
pub fn insert_event_with_id(
    tx: &Transaction<'_>,
    actor: &Actor,
    now_ms: i64,
    ev: &NewEvent,
) -> Result<(u64, String), StoreError> {
    // Finalization may run on a later maintenance tick or worker ACK. Preserve
    // the original caller for this event only, not the rest of its transaction.
    let initiator = matches!(ev.kind.as_str(), "swarm.pause_requested" | "swarm.pause_timeout" | "swarm.paused")
        .then(|| ev.payload["requestedBy"].as_str()).flatten()
        .filter(|_| ev.payload["transport"].is_string())
        .map(|id| Actor { kind: "client".into(), id: Some(id.to_string()) });
    let actor_json = serde_json::to_string(initiator.as_ref().unwrap_or(actor))
        .map_err(|e| StoreError::Invalid(format!("actor serialize: {e}")))?;
    let payload_json = serde_json::to_string(&ev.payload)
        .map_err(|e| StoreError::Invalid(format!("payload serialize: {e}")))?;
    let event_id = uuid_v4();
    tx.execute(
        "INSERT INTO events(event_id,occurred_at_ms,kind,actor_json,swarm_id,task_id,payload_json) \
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            event_id,
            now_ms,
            ev.kind,
            actor_json,
            ev.swarm_id,
            ev.task_id,
            payload_json
        ],
    )?;
    let seq = tx.last_insert_rowid();
    let seq =
        u64::try_from(seq).map_err(|_| StoreError::Corrupt(format!("negative event seq {seq}")))?;
    Ok((seq, event_id))
}
