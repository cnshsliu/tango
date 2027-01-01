//! Single-writer engine thread.
//!
//! The Engine owns the only writable SQLite connection. Connections talk to it
//! through [`EngineMsg`] over a channel; every mutating operation and every
//! request that needs committed data is routed through this thread.
//!
//! Committed events are fanned out to event subscriptions from this thread
//! after the transaction commits. Each subscription owns a bounded queue and a
//! pump thread that writes frames through its connection's writer thread, so a
//! slow subscriber never blocks the Engine.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::backup::{
    create_backup_with_cancel, list_backups, prune_backups, verify_backup, BackupKind,
    BackupSummary, VerifyReport,
};
use crate::events::{Actor, EventRecord, NewEvent};
use crate::lifecycle::{RuntimeLog, ShutdownSignal, SubscriptionLimits, MAX_SHUTDOWN_GRACE_MS};
use crate::paths::SwarmRoot;
use crate::protocol::{
    ErrorCode, EventFrame, Frame, HelloAck, Response, RpcError, StreamClosed, PROTOCOL_VERSION,
};
use crate::server::ConnectionHandle;
use crate::store::{Store, StoreError};
use crate::supervisor::{ProcessJournalOp, ProcessState, SpawnedProcess, StopOutcome, Supervisor};
use crate::upgrade::{
    prepare_upgrade, probe_newer_binary, read_state as read_upgrade_state, UpgradeState,
    EXIT_UPGRADE_RESTART,
};
use crate::util::now_ms;

pub const CAPABILITIES: &[&str] = &["events", "backup", "upgrade", "swarm"];

/// How long a subscription pump waits for the connection writer to acknowledge
/// an event frame. The connection's own write timeout is shorter (5 s); this
/// bound only protects against a lost writer thread.
const SUBSCRIPTION_FRAME_ACK_TIMEOUT: Duration = Duration::from_secs(10);

/// Matches an event kind against subscription filters: exact match or prefix
/// (`task.` matches `task.created`). An empty filter list matches everything.
pub fn kind_matches(kind: &str, filters: &[String]) -> bool {
    filters.is_empty()
        || filters
            .iter()
            .any(|entry| entry == kind || kind.starts_with(entry.as_str()))
}

/// The last completed backup, surfaced by `runtime.status`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LastBackupInfo {
    pub id: String,
    pub at_ms: i64,
    pub ok: bool,
}

/// State shared between the server, engine, idle thread, and connections.
pub struct SharedState {
    pub runtime_id: String,
    pub runtime_version: String,
    pub schema_version: i64,
    pub protocol_version: u32,
    pub started_at_ms: i64,
    pub started_instant: Instant,
    pub pid: u32,
    /// Identity of the binary actually started (cached before upgrades may replace the path).
    pub executable: Option<String>,
    pub binary_sha256: Option<String>,
    pub executable_modified_at_ms: Option<u64>,
    pub draining: AtomicBool,
    /// Requests accepted for the Engine and not yet completed (used by drain).
    /// A request is counted when the connection reader enqueues it, so requests
    /// waiting in the Engine channel are included.
    pub active_requests: AtomicUsize,
    /// Mutating requests in flight (used by idle exit; read-only requests never
    /// touch this counter).
    pub active_mutations: AtomicUsize,
    /// Active event subscriptions (Task 7).
    pub active_subscriptions: AtomicUsize,
    /// Subscription streams told to send `stream_closed` during drain and not
    /// yet finished writing it. Used by the lifecycle to give pumps a bounded
    /// moment to flush before hard-closing connections.
    pub pending_stream_closes: AtomicUsize,
    /// Backup jobs in flight (Task 9).
    pub active_backups: AtomicUsize,
    /// Supervised processes still running (Task 8).
    pub active_processes: AtomicUsize,
    pub last_backup: Mutex<Option<LastBackupInfo>>,
    /// Serializes request admission with drain completion. The bool becomes
    /// true when the drain wait ends, closing admission for new requests.
    drain_lock: Mutex<bool>,
    drain_cv: Condvar,
}

impl SharedState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        runtime_id: String,
        runtime_version: String,
        schema_version: i64,
        started_at_ms: i64,
        started_instant: Instant,
        pid: u32,
    ) -> Self {
        let (executable, binary_sha256, executable_modified_at_ms) = match std::env::current_exe() {
            Ok(path) => {
                let digest = std::fs::read(&path).ok().map(|bytes| crate::objects::sha256_hex(&bytes));
                let modified = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64);
                (Some(path.display().to_string()), digest, modified)
            }
            Err(_) => (None, None, None),
        };
        Self {
            runtime_id,
            runtime_version,
            schema_version,
            protocol_version: PROTOCOL_VERSION,
            started_at_ms,
            started_instant,
            pid,
            executable,
            binary_sha256,
            executable_modified_at_ms,
            draining: AtomicBool::new(false),
            active_requests: AtomicUsize::new(0),
            active_mutations: AtomicUsize::new(0),
            active_subscriptions: AtomicUsize::new(0),
            pending_stream_closes: AtomicUsize::new(0),
            active_backups: AtomicUsize::new(0),
            active_processes: AtomicUsize::new(0),
            last_backup: Mutex::new(None),
            drain_lock: Mutex::new(false),
            drain_cv: Condvar::new(),
        }
    }

    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::SeqCst)
    }

    /// Marks the runtime as draining as soon as shutdown is requested, so
    /// subsequent mutating requests are rejected immediately.
    pub fn start_draining(&self) {
        self.draining.store(true, Ordering::SeqCst);
    }

    /// Admits one request before it is enqueued to the Engine. Returns false
    /// once the drain wait has completed and new requests are closed out.
    pub fn try_start_request(&self) -> bool {
        let gate = self.drain_lock.lock().unwrap_or_else(|p| p.into_inner());
        if *gate {
            return false;
        }
        self.active_requests.fetch_add(1, Ordering::SeqCst);
        true
    }

    pub fn request_finished(&self) {
        let prev = self.active_requests.fetch_sub(1, Ordering::SeqCst);
        debug_assert!(prev > 0, "request_finished called without matching start");
        let _guard = self.drain_lock.lock().unwrap_or_else(|p| p.into_inner());
        self.drain_cv.notify_all();
    }

    pub fn mutation_started(&self) {
        self.active_mutations.fetch_add(1, Ordering::SeqCst);
    }

    pub fn mutation_finished(&self) {
        let prev = self.active_mutations.fetch_sub(1, Ordering::SeqCst);
        debug_assert!(prev > 0, "mutation_finished called without matching start");
    }

    /// Waits until no request or backup job is in flight, or `deadline` passes.
    /// Once it returns (whether drained or timed out) the admission gate is
    /// closed, so no new request can start after this point.
    pub fn wait_requests_drained(&self, deadline: Instant) -> bool {
        let mut guard = self.drain_lock.lock().unwrap_or_else(|p| p.into_inner());
        let drained = loop {
            if self.active_requests.load(Ordering::SeqCst) == 0
                && self.active_backups.load(Ordering::SeqCst) == 0
            {
                break true;
            }
            let now = Instant::now();
            if now >= deadline {
                break false;
            }
            let (next, _) = self
                .drain_cv
                .wait_timeout(guard, deadline.saturating_duration_since(now))
                .unwrap_or_else(|p| p.into_inner());
            guard = next;
        };
        *guard = true;
        self.drain_cv.notify_all();
        drained
    }

    pub fn set_last_backup(&self, info: Option<LastBackupInfo>) {
        *self.last_backup.lock().unwrap_or_else(|p| p.into_inner()) = info;
    }

    fn increment_pending_stream_closes(&self) {
        self.pending_stream_closes.fetch_add(1, Ordering::SeqCst);
    }

    fn decrement_pending_stream_closes(&self) {
        let mut current = self.pending_stream_closes.load(Ordering::SeqCst);
        while current > 0 {
            match self.pending_stream_closes.compare_exchange_weak(
                current,
                current - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }
}

/// Handshake facts read by connection threads from the Engine thread.
#[derive(Debug, Clone)]
pub struct HandshakeInfo {
    pub runtime_id: String,
    pub runtime_version: String,
    pub schema_version: i64,
    pub last_event_seq: u64,
    pub pid: u32,
}

/// Result of a backup job handed back to the Engine thread.
pub struct BackupJobSuccess {
    pub summary: BackupSummary,
    pub object_count: usize,
    pub database_bytes: u64,
}

pub struct WorkerStopSuccess {
    pub swarm_id: String,
    pub member_id: String,
    pub process_id: String,
    pub outcome: StopOutcome,
}

pub struct BrokerJobMeta {
    pub action_id: String,
    pub swarm_id: String,
    pub task_id: Option<String>,
    pub member_id: String,
    pub secret_name: String,
    pub method: String,
    pub host: String,
}

pub struct BrokerReply {
    pub status: u16,
    pub content_type: String,
    pub body: String,
    pub attempts: usize,
    pub retried_statuses: Vec<u16>,
}

pub struct ModelJobMeta {
    pub direct_ids: Vec<String>,
    pub lease_id: String,
    pub fencing_token: i64,
    pub action_id: String,
    pub swarm_id: String,
    pub task_id: String,
    pub member_id: String,
    pub host: String,
    pub model: String,
    pricing: Option<crate::model_proxy::ModelPricing>,
}

/// In-memory budget reservation held by an in-flight priced model request.
/// Reservations are only tracked on the Engine thread and never persisted;
/// they keep concurrent requests from each passing a stale pre-request check.
#[derive(Clone)]
struct ModelReservation {
    job_id: u64,
    /// The request's own swarm plus every ancestor swarm.
    swarm_ids: Vec<String>,
    task_id: String,
    member_id: String,
    amount_cny: f64,
}

struct ModelReservePlan {
    /// Cost bound known before the upstream call (input upper bound + capped output).
    fixed_cny: f64,
    /// True when output pricing is positive and the request has no max-token cap,
    /// so the reservation must cover the whole remaining allowance.
    output_unbounded: bool,
}

pub struct ModelReply {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: String,
    pub body_bytes: usize,
}

pub enum BrokerRequestStart {
    Deferred,
    Immediate(Value),
}

pub enum JobOutcome {
    Backup {
        result: Result<BackupJobSuccess, RpcError>,
    },
    Verify {
        result: Result<VerifyReport, RpcError>,
    },
    PrepareUpgrade {
        result: Result<UpgradeState, RpcError>,
    },
    SpawnWorker {
        swarm_id: String,
        member_id: String,
        result: Result<SpawnedProcess, RpcError>,
    },
    StopWorker {
        result: Result<WorkerStopSuccess, RpcError>,
    },
    BrokerHttp {
        meta: BrokerJobMeta,
        result: Result<BrokerReply, RpcError>,
    },
    ModelResponse {
        meta: ModelJobMeta,
        result: Result<ModelReply, RpcError>,
    },
}

/// Messages accepted by the Engine thread.
pub enum EngineMsg {
    HandshakeInfo {
        reply: Sender<Result<HandshakeInfo, RpcError>>,
    },
    Request {
        conn: ConnectionHandle,
        id: String,
        method: String,
        params: Value,
    },
    Cancel {
        conn_id: u64,
        id: String,
    },
    Emit {
        actor: Actor,
        event: NewEvent,
        now_ms: i64,
        done: Option<Sender<Result<u64, String>>>,
    },
    ConnectionClosed {
        conn_id: u64,
    },
    CloseSubscriptions {
        reason: String,
        done: Sender<usize>,
    },
    CompleteJob {
        job_id: u64,
        outcome: JobOutcome,
    },
    TriggerAutoBackup,
    CancelBackupJobs,
    ProcessJournal {
        op: ProcessJournalOp,
        reply: Sender<Result<(), String>>,
    },
    SetSupervisor {
        supervisor: Arc<Supervisor>,
        reply: Sender<()>,
    },
    DashboardCall {
        method: String,
        params: Value,
        reply: Sender<Result<Value, RpcError>>,
    },
    SweepExpiredLeases {
        done: Sender<Result<usize, String>>,
    },
    ProcessIntegrationQueue {
        done: Sender<Result<usize, String>>,
    },
    ScheduleFairShare {
        done: Sender<Result<usize, String>>,
    },
    AdvanceUpgradeDrain,
    MaybeAutoAdoptUpgrade,
    ArchiveCompleted {
        done: Sender<Result<usize, String>>,
    },
    Shutdown {
        done: Sender<Result<(), String>>,
    },
}

/// Handle used by the server, lifecycle, and other threads to talk to the
/// Engine. Cloning is cheap; all clones share one Engine thread.
#[derive(Clone)]
pub struct EngineHandle {
    tx: Sender<EngineMsg>,
    shared: Arc<SharedState>,
    join: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl EngineHandle {
    pub fn shared(&self) -> &Arc<SharedState> {
        &self.shared
    }

    pub fn send(&self, msg: EngineMsg) -> Result<(), String> {
        self.tx
            .send(msg)
            .map_err(|_| "engine is not running".to_string())
    }

    pub fn handshake_info(&self) -> Result<HandshakeInfo, RpcError> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(EngineMsg::HandshakeInfo { reply })
            .map_err(|_| RpcError::new(ErrorCode::Internal, "runtime unavailable"))?;
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(result) => result,
            Err(_) => Err(RpcError::new(ErrorCode::Internal, "runtime unavailable")),
        }
    }

    pub fn connection_closed(&self, conn_id: u64) {
        let _ = self.tx.send(EngineMsg::ConnectionClosed { conn_id });
    }

    pub fn cancel(&self, conn_id: u64, id: String) {
        let _ = self.tx.send(EngineMsg::Cancel { conn_id, id });
    }

    /// Appends one event inside a write transaction and returns its sequence.
    pub fn emit(&self, actor: Actor, event: NewEvent, now_ms: i64) -> Result<u64, String> {
        let (done, rx) = mpsc::channel();
        self.tx
            .send(EngineMsg::Emit {
                actor,
                event,
                now_ms,
                done: Some(done),
            })
            .map_err(|_| "engine is not running".to_string())?;
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(result) => result,
            Err(_) => Err("engine did not answer the emit request".to_string()),
        }
    }

    /// Queues `stream_closed { reason }` to every active subscription and
    /// removes them from the Engine registry. Returns how many were closed.
    /// The pumps flush the close frame asynchronously and then close their
    /// connections.
    pub fn close_subscriptions(&self, reason: &str) -> usize {
        let (done, rx) = mpsc::channel();
        if self
            .tx
            .send(EngineMsg::CloseSubscriptions {
                reason: reason.to_string(),
                done,
            })
            .is_err()
        {
            return 0;
        }
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(count) => count,
            Err(_) => 0,
        }
    }

    /// Requests an automatic backup job (skipped if one is already running).
    pub fn trigger_auto_backup(&self) {
        let _ = self.tx.send(EngineMsg::TriggerAutoBackup);
    }

    /// Flags every in-flight backup job for cancellation (drain timeout path).
    pub fn cancel_backup_jobs(&self) {
        let _ = self.tx.send(EngineMsg::CancelBackupJobs);
    }

    /// Installs the runtime's Supervisor so status and idle/busy checks see
    /// live supervised process counts.
    pub fn set_supervisor(&self, supervisor: Arc<Supervisor>) {
        let (reply, rx) = mpsc::channel();
        if self
            .tx
            .send(EngineMsg::SetSupervisor { supervisor, reply })
            .is_ok()
        {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
    }

    /// Requests a sweep of expired task leases (lease recovery).
    pub fn sweep_expired_leases(&self) {
        let (done, rx) = mpsc::channel();
        if self.tx.send(EngineMsg::SweepExpiredLeases { done }).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
    }

    /// Serial integration tick: merges any queued completed-task branches into their Swarm's
    /// integration branch from the Engine thread.
    pub fn process_integration_queue(&self) {
        let (done, rx) = mpsc::channel();
        if self
            .tx
            .send(EngineMsg::ProcessIntegrationQueue { done })
            .is_ok()
        {
            let _ = rx.recv_timeout(Duration::from_secs(30));
        }
    }

    /// Fair-share dispatch tick for the runtime-wide active lease capacity.
    pub fn schedule_fair_share(&self) {
        let (done, rx) = mpsc::channel();
        if self.tx.send(EngineMsg::ScheduleFairShare { done }).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
    }

    /// Ensures every completed Swarm has an automatic durable archive document.
    pub fn archive_completed_swarms(&self) {
        let (done, rx) = mpsc::channel();
        if self.tx.send(EngineMsg::ArchiveCompleted { done }).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(10));
        }
    }

    pub fn advance_upgrade_drain(&self) {
        let _ = self.tx.send(EngineMsg::AdvanceUpgradeDrain);
    }

    pub fn maybe_auto_adopt_upgrade(&self) {
        let _ = self.tx.send(EngineMsg::MaybeAutoAdoptUpgrade);
    }

    /// Executes a dashboard/UI protocol method through the Engine thread.
    pub fn dashboard_call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(EngineMsg::DashboardCall {
                method: method.to_string(),
                params,
                reply,
            })
            .map_err(|_| RpcError::new(ErrorCode::Internal, "runtime unavailable"))?;
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(result) => result,
            Err(_) => Err(RpcError::new(ErrorCode::Internal, "runtime unavailable")),
        }
    }

    /// Creates a durable journal that commits process transitions through the
    /// Engine thread and broadcasts their events.
    pub fn process_journal(&self) -> crate::supervisor::EngineJournal {
        let tx = self.tx.clone();
        crate::supervisor::EngineJournal::new(Box::new(move |op| {
            let (reply, rx) = mpsc::channel();
            tx.send(EngineMsg::ProcessJournal { op, reply })
                .map_err(|_| "engine is not running".to_string())?;
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(result) => result,
                Err(_) => Err("process journal update timed out".to_string()),
            }
        }))
    }

    /// Stops the Engine: checkpoints the WAL, closes the Store, and joins the
    /// Engine thread. Safe to call once from the lifecycle thread.
    pub fn shutdown(&self) -> Result<(), String> {
        let (done, rx) = mpsc::channel();
        let result = match self.tx.send(EngineMsg::Shutdown { done }) {
            Ok(()) => match rx.recv_timeout(Duration::from_secs(10)) {
                Ok(result) => result,
                Err(_) => Err("engine shutdown timed out".to_string()),
            },
            Err(_) => Ok(()),
        };
        let handle = self.join.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
        result
    }
}

/// True for RPC methods that change runtime state and therefore block idle exit
/// and are rejected while draining.
pub fn is_mutating_method(method: &str) -> bool {
    matches!(
        method,
        "runtime.shutdown" | "runtime.prepareUpgrade" | "backup.create" | "model.route"
    ) || crate::collab::is_write_method(method)
        || crate::memory::is_write_method(method)
        || crate::remote::is_write_method(method)
        || method.starts_with("remote.")
        || crate::delivery::is_write_method(method)
        || matches!(method, "worker.spawn" | "worker.stop" | "swarm.launchWorkers")
}

/// Consume pause markers in the resume transaction. Only the exact local
/// `swarm launch` invocation is resumable; never replay arbitrary programs,
/// shell commands, custom arguments or environment from the process journal.
fn resumable_workers(tx: &Transaction<'_>, root: &SwarmRoot, sid: &str) -> Result<Vec<Value>, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT m.id,p.spec_json FROM swarm_members m
         JOIN runtime_meta r ON r.key='paused_worker:' || m.id
         JOIN supervised_processes p ON p.id=r.value AND p.owner_id=m.id
         JOIN swarms s ON m.swarm_id=s.id
         WHERE m.swarm_id=?1 AND s.template_id='software-delivery'
         AND m.status='idle' AND m.node_id IS NULL AND m.role IN ('implementer','tester')
         AND p.owner_kind='swarm_member' AND p.state IN ('stopped','exited')
         AND NOT EXISTS(SELECT 1 FROM supervised_processes newer
             WHERE newer.owner_kind=p.owner_kind AND newer.owner_id=m.id AND newer.rowid>p.rowid)"
    )?;
    let mut workers = Vec::new();
    let exe = std::env::current_exe().ok();
    for row in stmt.query_map(params![sid], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))? {
        let (mid, raw) = row?;
        let Ok(spec) = serde_json::from_str::<Value>(&raw) else { continue };
        let Some(program) = spec["args"][9].as_str() else { continue };
        let program_path = std::path::Path::new(program);
        let tango_name = format!("tango{}", std::env::consts::EXE_SUFFIX);
        if !program_path.is_absolute() || program_path.file_name() != Some(tango_name.as_ref()) {
            continue;
        }
        let args = json!(["worker","agent-loop","--root",root.path(),"--swarm",sid,"--member",mid,"--program",program]);
        if exe.as_ref().is_some_and(|path| spec["program"] == json!(path))
            && spec["args"] == args && spec["cwd"] == json!(root.path())
        {
            workers.push(json!({"swarmId":sid,"memberId":mid,"args":args}));
        }
    }
    tx.execute("DELETE FROM runtime_meta WHERE key IN (
        SELECT 'paused_worker:' || id FROM swarm_members WHERE swarm_id=?1)", params![sid])?;
    Ok(workers)
}

/// Native supervision: a trusted local `swarm launch` agent-loop that exits
/// unexpectedly while its project is still running is re-spawned under the same
/// supervisor rules, bounded per member to prevent crash loops. Only processes
/// that exited after this Runtime started qualify; historical rows never replay.
#[allow(clippy::type_complexity)]
fn auto_restart_candidates(
    tx: &Transaction<'_>,
    root_path: &std::path::Path,
    now_ms: i64,
    started_at_ms: i64,
    events: &mut Vec<NewEvent>,
) -> Result<Vec<(String, String, std::path::PathBuf, Vec<String>, std::path::PathBuf)>, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT p.id,m.swarm_id,m.id,p.spec_json,s.template_id,m.role,m.node_id,m.status \
         FROM supervised_processes p JOIN swarm_members m ON m.id=p.owner_id
         JOIN swarms s ON s.id=m.swarm_id
         WHERE p.owner_kind='swarm_member' AND p.state IN ('exited','failed')
           AND p.ended_at_ms IS NOT NULL AND p.ended_at_ms >= ?1
           AND s.state IN ('running','created')
           AND m.status!='stopped' AND m.role IN ('implementer','tester') AND m.node_id IS NULL
           AND NOT EXISTS(SELECT 1 FROM runtime_meta r WHERE r.key='worker_restart_seen:' || p.id)
           AND NOT EXISTS(SELECT 1 FROM supervised_processes newer
             WHERE newer.owner_kind=p.owner_kind AND newer.owner_id=p.owner_id AND newer.rowid>p.rowid)
           AND NOT EXISTS(SELECT 1 FROM supervised_processes active
             WHERE active.owner_kind=p.owner_kind AND active.owner_id=p.owner_id
               AND active.state IN ('starting','running'))",
    )?;
    let rows = stmt.query_map(params![started_at_ms], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
            r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?,
            r.get::<_, String>(5)?, r.get::<_, Option<String>>(6)?, r.get::<_, String>(7)?))
    })?.collect::<Result<Vec<_>, _>>()?;
    let exe = std::env::current_exe().ok();
    let mut restarts = Vec::new();
    for (process_id, swarm_id, member_id, raw, template, role, node, _member_status) in rows {
        tx.execute("INSERT OR IGNORE INTO runtime_meta(key,value) VALUES(?1,?2)",
            params![format!("worker_restart_seen:{process_id}"), "1"])?;
        if template.as_deref() != Some("software-delivery") || !matches!(role.as_str(), "implementer"|"tester") || node.is_some() {
            continue;
        }
        let Ok(spec) = serde_json::from_str::<Value>(&raw) else { continue };
        let Some(program) = spec["args"][9].as_str() else { continue };
        let program_path = std::path::Path::new(program);
        let tango_name = format!("tango{}", std::env::consts::EXE_SUFFIX);
        if !program_path.is_absolute() || program_path.file_name() != Some(tango_name.as_ref()) {
            continue;
        }
        let args = json!(["worker","agent-loop","--root",root_path,"--swarm",swarm_id,"--member",member_id,"--program",program]);
        let spec_program: Option<std::path::PathBuf> = spec["program"].as_str().map(std::path::PathBuf::from);
        let spec_cwd: Option<std::path::PathBuf> = spec["cwd"].as_str().map(std::path::PathBuf::from);
        if !exe.as_ref().is_some_and(|path| spec_program.as_ref() == Some(path))
            || spec["args"] != args || spec_cwd.as_deref() != Some(root_path)
        {
            continue;
        }
        let count_key = format!("worker_restart_count:{member_id}");
        let previous: Option<String> = tx.query_row(
            "SELECT value FROM runtime_meta WHERE key=?1", params![count_key], |r| r.get(0),
        ).optional()?;
        let prev = previous.and_then(|v| serde_json::from_str::<Value>(&v).ok()).unwrap_or(Value::Null);
        let window_start = prev["windowStartMs"].as_i64().filter(|w| now_ms.saturating_sub(*w) < 600_000).unwrap_or(now_ms);
        let count = if window_start == now_ms { 1 } else { prev["count"].as_i64().unwrap_or(0) + 1 };
        let state = json!({"count": count, "windowStartMs": window_start});
        tx.execute(
            "INSERT INTO runtime_meta(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![count_key, state.to_string()],
        )?;
        if count > 3 {
            events.push(NewEvent::new("member.worker_restart_exhausted", json!({
                "swarmId": swarm_id, "memberId": member_id, "processId": process_id,
                "restartsInWindow": count - 1, "windowMs": 600_000,
                "reason": "worker exited repeatedly; automatic restart stopped, review logs and relaunch",
            })));
            continue;
        }
        events.push(NewEvent::new("member.worker_auto_restart", json!({
            "swarmId": swarm_id, "memberId": member_id, "previousProcessId": process_id,
            "restartInWindow": count, "maxRestarts": 3,
        })));
        restarts.push((swarm_id, member_id, spec_program.unwrap(), args.as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect(), root_path.to_path_buf()));
    }
    Ok(restarts)
}

fn clear_worker_binding(tx: &Transaction<'_>, id: &str, now: i64) -> rusqlite::Result<()> {
    // A delayed exit/stop must never clear the replacement's identity or heartbeat.
    tx.execute(
        "UPDATE swarm_members SET process_id=NULL, last_heartbeat_ms=NULL, updated_at_ms=?2
         WHERE process_id=?1 AND id=(SELECT owner_id FROM supervised_processes
         WHERE id=?1 AND owner_kind='swarm_member')",
        params![id, now],
    )?;
    Ok(())
}

fn process_alive(pid: Option<u32>) -> bool {
    let Some(pid) = pid else { return false; };
    #[cfg(unix)]
    {
        if pid == 0 || pid > i32::MAX as u32 { return false; }
        let rc = unsafe { libc::kill(pid as i32, 0) };
        rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    { let _ = pid; true }
}

pub struct Engine;

impl Engine {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        root: SwarmRoot,
        store: Store,
        shared: Arc<SharedState>,
        signal: Arc<ShutdownSignal>,
        log: RuntimeLog,
        default_shutdown_grace_ms: u64,
        subscription_limits: SubscriptionLimits,
        backup_keep: usize,
        risk_policy: crate::config::RiskPolicy,
        model_proxy: Option<crate::config::ModelProxyConfig>,
        max_frame_bytes: usize,
        upgrade_auto_adopt: bool,
        upgrade_binary: Option<PathBuf>,
        upgrade_check_interval: Duration,
    ) -> Result<EngineHandle, crate::lifecycle::ServerError> {
        let mut model_routes = HashMap::new();
        if let Some(mut proxy) = model_proxy {
            let mut routes = std::mem::take(&mut proxy.routes);
            routes.extend(std::mem::take(&mut proxy.task_routes));
            if !proxy.url.is_empty() {
                routes.insert(String::new(), proxy);
            }
            for (key, config) in routes {
                let guard = config.upstream_guard()
                    .map_err(|e| crate::lifecycle::ServerError::Store(e.to_string()))?;
                model_routes.insert(key, (config, Arc::new(guard)));
            }
        }
        let (tx, rx) = mpsc::channel::<EngineMsg>();
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let handle_shared = shared.clone();
        let engine_tx = tx.clone();
        let join = std::thread::Builder::new()
            .name("swarm-engine".into())
            .spawn(move || {
                let mut core = EngineCore {
                    root,
                    store: Some(store),
                    shared,
                    signal,
                    log,
                    default_shutdown_grace_ms,
                    subscription_limits,
                    backup_keep: backup_keep.max(1),
                    risk_policy,
                    model_routes,
                    model_reservations: Vec::new(),
                    started_at_ms: now_ms(),
                    max_frame_bytes,
                    engine_tx,
                    next_job_id: 0,
                    pending_jobs: HashMap::new(),
                    next_subscription_id: 0,
                    subscriptions: HashMap::new(),
                    cancelled: HashSet::new(),
                    active: HashSet::new(),
                    supervisor: None,
                    pending_upgrade: None,
                    upgrade_auto_adopt,
                    upgrade_binary,
                    upgrade_check_interval,
                    last_upgrade_check: Instant::now(),
                };
                let _ = ready_tx.send(());
                core.run(rx);
            })
            .map_err(|e| {
                crate::lifecycle::ServerError::Internal(format!("spawn engine thread: {e}"))
            })?;
        if ready_rx.recv_timeout(Duration::from_secs(5)).is_err() {
            let _ = join.join();
            return Err(crate::lifecycle::ServerError::Internal(
                "engine did not start".into(),
            ));
        }
        Ok(EngineHandle {
            tx,
            shared: handle_shared,
            join: Arc::new(Mutex::new(Some(join))),
        })
    }
}

enum Handled {
    Response(Response),
    ResponseAndStart {
        response: Response,
        subscription: SubscriptionHandle,
    },
    /// Request stays in flight until a background job posts `CompleteJob`.
    Deferred,
    Shutdown {
        response: Response,
        grace_ms: Option<u64>,
    },
}

struct SubscriptionEntry {
    conn_id: u64,
    filters: Vec<String>,
    handle: SubscriptionHandle,
}

enum QueueItem {
    Event(EventFrame, usize),
    /// Catch-up event streamed from the database during subscribe. History
    /// replay is not subject to the live backlog queue bound; only newly
    /// broadcast events count toward `SubscriptionLimits`.
    ReplayEvent(EventFrame),
    Boundary(u64),
    Closed(String),
}

#[derive(Default)]
struct SubState {
    queue: VecDeque<QueueItem>,
    queued_events: usize,
    queued_bytes: usize,
    /// No further events are accepted (lag overflow or shutdown close queued).
    closed: bool,
    /// Unsubscribed or connection gone: pump exits without sending anything.
    stop: bool,
    finished: bool,
    shutdown_counted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushOutcome {
    Ok,
    Lag,
    Closed,
}

struct SubscriptionInner {
    subscription_id: String,
    conn: ConnectionHandle,
    limits: SubscriptionLimits,
    initial_cursor: u64,
    shared: Arc<SharedState>,
    state: Mutex<SubState>,
    cv: Condvar,
}

#[derive(Clone)]
struct SubscriptionHandle {
    inner: Arc<SubscriptionInner>,
}

impl SubscriptionHandle {
    fn new(
        subscription_id: String,
        conn: ConnectionHandle,
        limits: SubscriptionLimits,
        initial_cursor: u64,
        shared: Arc<SharedState>,
    ) -> Self {
        Self {
            inner: Arc::new(SubscriptionInner {
                subscription_id,
                conn,
                limits,
                initial_cursor,
                shared,
                state: Mutex::new(SubState::default()),
                cv: Condvar::new(),
            }),
        }
    }

    fn push(&self, frame: EventFrame) -> PushOutcome {
        let encoded_len = serde_json::to_string(&Frame::Event(frame.clone()))
            .map(|text| text.len())
            .unwrap_or(usize::MAX);
        let mut st = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        if st.closed || st.stop {
            return PushOutcome::Closed;
        }
        let exceeds_frames = st.queued_events.saturating_add(1) > self.inner.limits.max_frames;
        let exceeds_bytes =
            st.queued_bytes.saturating_add(encoded_len) > self.inner.limits.max_bytes;
        if exceeds_frames || exceeds_bytes {
            // Consumer fell too far behind: drop queued work (including replay
            // boundaries) and enqueue one terminal close frame for the pump.
            st.queue.clear();
            st.queued_events = 0;
            st.queued_bytes = 0;
            st.closed = true;
            st.queue.push_back(QueueItem::Closed("lag".to_string()));
            self.inner.cv.notify_all();
            return PushOutcome::Lag;
        }
        st.queued_events += 1;
        st.queued_bytes = st.queued_bytes.saturating_add(encoded_len);
        st.queue.push_back(QueueItem::Event(frame, encoded_len));
        self.inner.cv.notify_all();
        PushOutcome::Ok
    }

    fn push_replay(&self, frame: EventFrame) -> PushOutcome {
        let mut st = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        if st.closed || st.stop {
            return PushOutcome::Closed;
        }
        st.queue.push_back(QueueItem::ReplayEvent(frame));
        self.inner.cv.notify_all();
        PushOutcome::Ok
    }

    fn push_boundary(&self, seq: u64) {
        let mut st = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        if st.closed || st.stop {
            return;
        }
        st.queue.push_back(QueueItem::Boundary(seq));
        self.inner.cv.notify_all();
    }

    /// Queues a terminal close frame for drain/shutdown. Existing queued
    /// events stay ahead of it so subscribers can read final events.
    fn begin_shutdown_close(&self, reason: &str) {
        let mut st = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        if st.closed || st.stop || st.finished {
            return;
        }
        st.closed = true;
        st.shutdown_counted = true;
        self.inner.shared.increment_pending_stream_closes();
        st.queue.push_back(QueueItem::Closed(reason.to_string()));
        self.inner.cv.notify_all();
    }

    /// Stops only this subscription; the connection stays open.
    fn stop(&self) {
        let mut st = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        st.stop = true;
        st.queue.clear();
        st.queued_events = 0;
        st.queued_bytes = 0;
        self.inner.cv.notify_all();
    }

    fn start_pump(&self) {
        let inner = self.inner.clone();
        let name = format!("swarm-sub-{}", self.inner.subscription_id);
        if std::thread::Builder::new()
            .name(name)
            .spawn(move || pump_loop(inner))
            .is_err()
        {
            self.inner.conn.close();
            let mut st = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
            st.finished = true;
            if st.shutdown_counted {
                st.shutdown_counted = false;
                self.inner.shared.decrement_pending_stream_closes();
            }
        }
    }
}

fn pump_loop(inner: Arc<SubscriptionInner>) {
    inner.run_pump();
    let mut st = inner.state.lock().unwrap_or_else(|p| p.into_inner());
    st.finished = true;
    if st.shutdown_counted {
        st.shutdown_counted = false;
        inner.shared.decrement_pending_stream_closes();
    }
    inner.cv.notify_all();
}

impl SubscriptionInner {
    fn is_stopped(&self) -> bool {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).stop
    }

    fn run_pump(&self) {
        let mut cursor = self.initial_cursor;
        loop {
            let item = {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                loop {
                    if st.stop {
                        return;
                    }
                    if let Some(item) = st.queue.pop_front() {
                        if let QueueItem::Event(_, len) = &item {
                            st.queued_events = st.queued_events.saturating_sub(1);
                            st.queued_bytes = st.queued_bytes.saturating_sub(*len);
                        }
                        break item;
                    }
                    st = self.cv.wait(st).unwrap_or_else(|p| p.into_inner());
                }
            };
            match item {
                QueueItem::Event(frame, _) | QueueItem::ReplayEvent(frame) => {
                    if self.is_stopped() {
                        return;
                    }
                    let seq = frame.seq;
                    if self
                        .conn
                        .send_frame_ack(Frame::Event(frame), SUBSCRIPTION_FRAME_ACK_TIMEOUT)
                    {
                        if seq > cursor {
                            cursor = seq;
                        }
                    } else {
                        self.conn.close();
                        return;
                    }
                }
                QueueItem::Boundary(seq) => {
                    if self.is_stopped() {
                        return;
                    }
                    if seq > cursor {
                        cursor = seq;
                    }
                }
                QueueItem::Closed(reason) => {
                    if self.is_stopped() {
                        return;
                    }
                    let frame = Frame::StreamClosed(StreamClosed {
                        subscription_id: self.subscription_id.clone(),
                        reason,
                        last_delivered_seq: cursor,
                    });
                    let _ = self
                        .conn
                        .send_frame_ack(frame, SUBSCRIPTION_FRAME_ACK_TIMEOUT);
                    self.conn.close();
                    return;
                }
            }
        }
    }
}

struct PendingJob {
    conn: Option<ConnectionHandle>,
    conn_id: Option<u64>,
    request_id: Option<String>,
    cancel: Option<Arc<AtomicBool>>,
    backup: bool,
    mutating: bool,
}

struct PendingUpgradeDrain {
    target_version: String,
    grace_ms: i64,
    deadline_at_ms: i64,
    paused_swarms: Vec<String>,
}

struct EngineCore {
    root: SwarmRoot,
    store: Option<Store>,
    shared: Arc<SharedState>,
    signal: Arc<ShutdownSignal>,
    log: RuntimeLog,
    default_shutdown_grace_ms: u64,
    subscription_limits: SubscriptionLimits,
    backup_keep: usize,
    risk_policy: crate::config::RiskPolicy,
    // The empty key is the optional legacy route. Exact routes never fall back on failure.
    model_routes: HashMap<String, (crate::config::ModelProxyConfig, Arc<crate::model_proxy::UpstreamGuard>)>,
    model_reservations: Vec<ModelReservation>,
    started_at_ms: i64,
    max_frame_bytes: usize,
    engine_tx: Sender<EngineMsg>,
    next_job_id: u64,
    pending_jobs: HashMap<u64, PendingJob>,
    next_subscription_id: u64,
    subscriptions: HashMap<String, SubscriptionEntry>,
    cancelled: HashSet<(u64, String)>,
    active: HashSet<(u64, String)>,
    supervisor: Option<Arc<Supervisor>>,
    pending_upgrade: Option<PendingUpgradeDrain>,
    upgrade_auto_adopt: bool,
    upgrade_binary: Option<PathBuf>,
    upgrade_check_interval: Duration,
    last_upgrade_check: Instant,
}

/// Conservative pre-request cost bound derived from one normalized request body.
///
/// Input tokens are bounded above by the UTF-8 bytes of the serialized body
/// plus fixed per-message chat-template overhead (tokenizers emit at most one
/// token per byte, plus role/template control tokens). Output is capped by
/// `max_completion_tokens`/`max_tokens` when present; without a cap and with a
/// positive output price the request reserves the whole remaining allowance so
/// only one uncapped request can be in flight against a capped budget.
fn model_reserve_plan(
    pricing: crate::model_proxy::ModelPricing,
    body: &Value,
    serialized_len: usize,
) -> ModelReservePlan {
    let message_count = body
        .get("messages")
        .and_then(Value::as_array)
        .map(|messages| messages.len() as u64)
        .unwrap_or(0);
    let input_upper_bound = (serialized_len as u64)
        .saturating_add(message_count.saturating_mul(64))
        .saturating_add(64);
    let output_cap = |key: &str| -> Option<u64> {
        body.get(key).and_then(Value::as_u64)
    };
    let output_cap = output_cap("max_completion_tokens").or_else(|| output_cap("max_tokens"));
    let fixed_cny = input_upper_bound as f64 * pricing.input_cny_per_million_tokens / 1_000_000.0
        + output_cap.unwrap_or(0) as f64 * pricing.output_cny_per_million_tokens / 1_000_000.0;
    ModelReservePlan {
        fixed_cny,
        output_unbounded: pricing.output_cny_per_million_tokens > 0.0 && output_cap.is_none(),
    }
}

/// Atomically checks every budget ceiling touched by a model request against
/// committed spend, delegated reservations and in-flight model reservations.
/// Returns the amount to reserve and the swarm lineage the reservation covers.
fn check_model_budget(
    tx: &Transaction<'_>,
    swarm_id: &str,
    member_id: &str,
    task_id: &str,
    plan: &ModelReservePlan,
    reservations: &[ModelReservation],
) -> Result<(f64, Vec<String>), RpcError> {
    let internal = |context: &str, error: rusqlite::Error| {
        RpcError::new(ErrorCode::Internal, format!("model budget {context}: {error}"))
    };
    let own: Option<(f64, f64)> = tx
        .query_row(
            "SELECT budget_cny,spent_cny FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| internal("swarm lookup", e))?;
    let Some((swarm_budget, swarm_spent)) = own else {
        return Err(RpcError::new(ErrorCode::NotFound, "swarm not found"));
    };
    let ancestors: Vec<(String, f64, f64)> = {
        let mut stmt = tx
            .prepare(
                "WITH RECURSIVE ancestors(id) AS ( \
                   SELECT parent_swarm_id FROM swarms WHERE id=?1 AND parent_swarm_id IS NOT NULL \
                   UNION ALL \
                   SELECT s.parent_swarm_id FROM swarms s JOIN ancestors a ON s.id=a.id \
                   WHERE s.parent_swarm_id IS NOT NULL) \
                 SELECT s.id,s.budget_cny,s.spent_cny FROM swarms s JOIN ancestors a ON s.id=a.id",
            )
            .map_err(|e| internal("ancestor prepare", e))?;
        let rows = stmt
            .query_map(params![swarm_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?, r.get::<_, f64>(2)?))
            })
            .map_err(|e| internal("ancestor query", e))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| internal("ancestor row", e))?);
        }
        out
    };
    let delegated_reserved: f64 = tx
        .query_row(
            "SELECT COALESCE(SUM(CASE WHEN d.budget_cny>c.spent_cny THEN d.budget_cny-c.spent_cny ELSE 0 END),0) \
             FROM delegations d JOIN swarms c ON c.id=d.child_swarm_id \
             WHERE d.parent_swarm_id=?1 AND d.status IN ('active','rework')",
            params![swarm_id],
            |r| r.get(0),
        )
        .map_err(|e| internal("delegation reserved lookup", e))?;
    let task: Option<(f64, f64)> = tx
        .query_row(
            "SELECT budget_cny,spent_cny FROM tasks WHERE id=?1 AND swarm_id=?2",
            params![task_id, swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| internal("task lookup", e))?;
    let member: Option<(f64, f64)> = tx
        .query_row(
            "SELECT budget_cny,spent_cny FROM swarm_members WHERE id=?1 AND swarm_id=?2",
            params![member_id, swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| internal("member lookup", e))?;

    let inflight_for_swarm = |id: &str| -> f64 {
        reservations
            .iter()
            .filter(|reservation| reservation.swarm_ids.iter().any(|s| s == id))
            .map(|reservation| reservation.amount_cny)
            .sum()
    };
    let inflight_for_task: f64 = reservations
        .iter()
        .filter(|reservation| reservation.task_id == task_id)
        .map(|reservation| reservation.amount_cny)
        .sum();
    let inflight_for_member: f64 = reservations
        .iter()
        .filter(|reservation| reservation.member_id == member_id)
        .map(|reservation| reservation.amount_cny)
        .sum();

    let mut availables: Vec<(String, f64)> = Vec::new();
    if swarm_budget > 0.0 {
        availables.push((
            format!("swarm {swarm_id}"),
            swarm_budget - swarm_spent - delegated_reserved - inflight_for_swarm(swarm_id),
        ));
    }
    for (id, budget, spent) in &ancestors {
        if *budget > 0.0 {
            availables.push((
                format!("ancestor swarm {id}"),
                budget - spent - inflight_for_swarm(id),
            ));
        }
    }
    if let Some((budget, spent)) = task {
        if budget > 0.0 {
            availables.push(("task".to_string(), budget - spent - inflight_for_task));
        }
    }
    if let Some((budget, spent)) = member {
        if budget > 0.0 {
            availables.push(("member".to_string(), budget - spent - inflight_for_member));
        }
    }

    for (scope, available) in &availables {
        if *available <= 1e-9 {
            return Err(RpcError::with_details(
                ErrorCode::Conflict,
                format!("model request blocked: {scope} budget exhausted"),
                json!({ "budgetExhausted": true, "scope": scope }),
            ));
        }
        if plan.fixed_cny > *available + 1e-9 {
            return Err(RpcError::with_details(
                ErrorCode::Conflict,
                format!(
                    "model request blocked: estimated cost {} CNY exceeds remaining {scope} budget {} CNY",
                    plan.fixed_cny, available
                ),
                json!({
                    "budgetExhausted": false,
                    "scope": scope,
                    "estimatedCostCny": plan.fixed_cny,
                    "remainingCny": available,
                }),
            ));
        }
    }
    let reserve_amount = if plan.output_unbounded {
        availables
            .iter()
            .map(|(_, available)| *available)
            .fold(plan.fixed_cny, f64::max)
    } else {
        plan.fixed_cny
    };
    let mut swarm_ids = vec![swarm_id.to_string()];
    for (id, _, _) in ancestors {
        swarm_ids.push(id);
    }
    Ok((reserve_amount, swarm_ids))
}

/// Records actual post-hoc usage cost into the single CNY ledger. Mirrors the
/// `cost.record` ledger updates (swarm, ancestors, member, task, resource_usage
/// and budget events) but never rejects an already-consumed upstream cost;
/// admission control happens before dispatch.
fn charge_model_usage(
    tx: &Transaction<'_>,
    swarm_id: &str,
    member_id: &str,
    task_id: &str,
    model: &str,
    usage: crate::model_proxy::TokenUsage,
    cost_cny: f64,
    now_ms: i64,
) -> Result<Vec<NewEvent>, StoreError> {
    let tx_err = |error: rusqlite::Error| StoreError::Invalid(format!("model usage charge: {error}"));
    let (budget, spent): (f64, f64) = tx
        .query_row(
            "SELECT budget_cny,spent_cny FROM swarms WHERE id=?1",
            params![swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(tx_err)?
        .unwrap_or((0.0, 0.0));
    let task_row: Option<(f64, f64)> = tx
        .query_row(
            "SELECT budget_cny,spent_cny FROM tasks WHERE id=?1 AND swarm_id=?2",
            params![task_id, swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarm_members SET spent_cny=spent_cny+?1, updated_at_ms=?2 WHERE id=?3 AND swarm_id=?4",
        params![cost_cny, now_ms, member_id, swarm_id],
    )
    .map_err(tx_err)?;
    tx.execute(
        "UPDATE swarms SET direct_spent_cny=direct_spent_cny+?1, \
         spent_cny=spent_cny+?1, updated_at_ms=?2 WHERE id=?3",
        params![cost_cny, now_ms, swarm_id],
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
        params![swarm_id, cost_cny, now_ms],
    )
    .map_err(tx_err)?;
    let mut task_paused_by_budget = false;
    let mut task_budget_state: Option<(f64, f64)> = None;
    if let Some((task_budget, task_spent)) = task_row {
        tx.execute(
            "UPDATE tasks SET spent_cny=spent_cny+?1, updated_at_ms=?2 WHERE id=?3",
            params![cost_cny, now_ms, task_id],
        )
        .map_err(tx_err)?;
        let new_task_spent = task_spent + cost_cny;
        task_budget_state = Some((task_budget, new_task_spent));
        let task_status: String = tx
            .query_row(
                "SELECT status FROM tasks WHERE id=?1",
                params![task_id],
                |r| r.get(0),
            )
            .map_err(tx_err)?;
        if task_budget > 0.0
            && new_task_spent >= task_budget - 1e-9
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
                .map_err(tx_err)?;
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
         VALUES(?1,?2,?3,'model',?4,'CNY',?5)",
        params![swarm_id, member_id, task_id, cost_cny, now_ms],
    )
    .map_err(tx_err)?;
    let new_spent = spent + cost_cny;
    let mut events = vec![NewEvent::new(
        "cost.recorded",
        json!({
            "swarmId": swarm_id,
            "memberId": member_id,
            "taskId": task_id,
            "kind": "model",
            "model": model,
            "amountCny": cost_cny,
            "inputTokens": usage.input_tokens,
            "outputTokens": usage.output_tokens,
            "spentCny": new_spent,
            "budgetCny": budget,
        }),
    )];
    if budget > 0.0 && new_spent >= budget - 1e-9 {
        events.push(NewEvent::new(
            "budget.exhausted",
            json!({ "swarmId": swarm_id, "spentCny": new_spent, "budgetCny": budget }),
        ));
    }
    if let Some((task_budget, new_task_spent)) = task_budget_state {
        if task_budget > 0.0 && new_task_spent >= task_budget - 1e-9 {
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
    events.extend(crate::collab::cost_alert_events(tx, swarm_id, spent, new_spent, budget, now_ms));
    Ok(events)
}

impl EngineCore {
    fn store(&self) -> &Store {
        self.store.as_ref().expect("engine store is open")
    }

    fn store_mut(&mut self) -> &mut Store {
        self.store.as_mut().expect("engine store is open")
    }

    fn run(&mut self, rx: Receiver<EngineMsg>) {
        while let Ok(msg) = rx.recv() {
            match msg {
                EngineMsg::HandshakeInfo { reply } => {
                    let _ = reply.send(self.handshake_info());
                }
                EngineMsg::Request {
                    conn,
                    id,
                    method,
                    params,
                } => {
                    self.on_request(conn, id, method, params);
                }
                EngineMsg::Cancel { conn_id, id } => {
                    if self.active.contains(&(conn_id, id.clone())) {
                        self.cancelled.insert((conn_id, id.clone()));
                        for job in self.pending_jobs.values() {
                            if job.conn_id == Some(conn_id)
                                && job.request_id.as_deref() == Some(id.as_str())
                            {
                                if let Some(cancel) = &job.cancel {
                                    cancel.store(true, Ordering::SeqCst);
                                }
                            }
                        }
                    }
                }
                EngineMsg::Emit {
                    actor,
                    event,
                    now_ms,
                    done,
                } => {
                    let result = self.commit_event(actor, event, now_ms);
                    if let Some(done) = done {
                        let _ = done.send(result);
                    }
                }
                EngineMsg::ConnectionClosed { conn_id } => {
                    self.cancelled.retain(|(c, _)| *c != conn_id);
                    self.remove_connection_subscriptions(conn_id);
                }
                EngineMsg::CloseSubscriptions { reason, done } => {
                    let closed = self.close_all_subscriptions(&reason);
                    let _ = done.send(closed);
                }
                EngineMsg::CompleteJob { job_id, outcome } => {
                    self.complete_job(job_id, outcome);
                }
                EngineMsg::TriggerAutoBackup => {
                    if self.shared.active_backups.load(Ordering::SeqCst) == 0 {
                        if let Err(error) =
                            self.start_backup_job(BackupKind::Auto, None, None, false)
                        {
                            self.log.warn(
                                "backup.auto_start_failed",
                                json!({ "error": error.message }),
                            );
                        }
                    }
                }
                EngineMsg::CancelBackupJobs => {
                    for job in self.pending_jobs.values() {
                        if job.backup {
                            if let Some(cancel) = &job.cancel {
                                cancel.store(true, Ordering::SeqCst);
                            }
                        }
                    }
                }
                EngineMsg::ProcessJournal { op, reply } => {
                    let result = self.handle_process_journal(op);
                    let _ = reply.send(result);
                }
                EngineMsg::SetSupervisor { supervisor, reply } => {
                    self.supervisor = Some(supervisor);
                    let _ = reply.send(());
                }
                EngineMsg::DashboardCall {
                    method,
                    params,
                    reply,
                } => {
                    let result = self.dashboard_call(&method, &params);
                    let _ = reply.send(result);
                }
                EngineMsg::SweepExpiredLeases { done } => {
                    let result = self.sweep_expired_leases();
                    let _ = done.send(result);
                }
                EngineMsg::ProcessIntegrationQueue { done } => {
                    let result = self.process_integration_queue();
                    let _ = done.send(result);
                }
                EngineMsg::AdvanceUpgradeDrain => {
                    self.advance_upgrade_drain();
                }
                EngineMsg::MaybeAutoAdoptUpgrade => {
                    self.maybe_auto_adopt_upgrade();
                }
                EngineMsg::ScheduleFairShare { done } => {
                    let result = self.schedule_fair_share();
                    let _ = done.send(result);
                }
                EngineMsg::ArchiveCompleted { done } => {
                    let result = self.archive_completed_swarms();
                    let _ = done.send(result);
                }
                EngineMsg::Shutdown { done } => {
                    let result = self.shutdown();
                    let _ = done.send(result);
                    break;
                }
            }
        }
    }

    fn handshake_info(&self) -> Result<HandshakeInfo, RpcError> {
        let last_event_seq = self.store().last_event_seq().map_err(|e| {
            RpcError::new(
                ErrorCode::Internal,
                format!("event sequence unavailable: {e}"),
            )
        })?;
        Ok(HandshakeInfo {
            runtime_id: self.shared.runtime_id.clone(),
            runtime_version: self.shared.runtime_version.clone(),
            schema_version: self.shared.schema_version,
            last_event_seq,
            pid: self.shared.pid,
        })
    }

    fn on_request(&mut self, conn: ConnectionHandle, id: String, method: String, params: Value) {
        let key = (conn.id(), id.clone());
        self.active.insert(key.clone());
        let mutating = is_mutating_method(&method);
        if mutating {
            self.shared.mutation_started();
        }

        let handled = if self.cancelled.remove(&key) {
            Handled::Response(Response::err(
                id.clone(),
                RpcError::new(ErrorCode::Cancelled, "request cancelled"),
            ))
        } else {
            self.dispatch(&id, &method, &params, &conn)
        };
        if !matches!(&handled, Handled::Deferred) {
            self.active.remove(&key);
        }

        match handled {
            Handled::Response(response) => {
                let _ = conn.respond_by_id(&id, response);
            }
            Handled::ResponseAndStart {
                response,
                subscription,
            } => {
                let _ = conn.respond_by_id(&id, response);
                // Start the pump only after the subscribe response is queued so
                // the writer emits the response before any replay/close frame.
                subscription.start_pump();
            }
            Handled::Deferred => {
                // Background job completion responds later and releases the
                // request/mutation counters and active key.
                return;
            }
            Handled::Shutdown { response, grace_ms } => {
                let acked = conn.respond_by_id_ack(&id, response, Duration::from_secs(2));
                if !acked {
                    self.log.info("runtime.shutdown_response_failed", json!({}));
                }
                let grace = grace_ms
                    .unwrap_or(self.default_shutdown_grace_ms)
                    .min(MAX_SHUTDOWN_GRACE_MS);
                self.signal.request(Some(grace), 0);
            }
        }

        if mutating {
            self.shared.mutation_finished();
        }
        self.shared.request_finished();
    }

    fn dispatch(
        &mut self,
        id: &str,
        method: &str,
        params: &Value,
        conn: &ConnectionHandle,
    ) -> Handled {
        if self.shared.is_draining() && is_mutating_method(method) && method != "runtime.shutdown" {
            return Handled::Response(Response::err(
                id,
                RpcError::new(ErrorCode::ShuttingDown, "runtime is shutting down"),
            ));
        }
        match method {
            "runtime.status" => match self.status() {
                Ok(value) => Handled::Response(Response::ok(id, value)),
                Err(error) => Handled::Response(Response::err(id, error)),
            },
            "runtime.shutdown" => {
                let grace = match params.get("graceMs") {
                    None | Some(Value::Null) => None,
                    Some(value) => match value.as_u64() {
                        Some(ms) => Some(ms.min(MAX_SHUTDOWN_GRACE_MS)),
                        None => {
                            return Handled::Response(Response::err(
                                id,
                                RpcError::invalid_request("graceMs must be a non-negative integer"),
                            ))
                        }
                    },
                };
                // Enter draining before the response is acknowledged and before
                // the lifecycle loop sees the shutdown signal, so any queued or
                // subsequent mutating request gets SHUTTING_DOWN.
                self.shared.start_draining();
                Handled::Shutdown {
                    response: Response::ok(id, json!({ "accepted": true })),
                    grace_ms: grace,
                }
            }
            "events.subscribe" => match self.subscribe(conn, params) {
                Ok((value, subscription)) => Handled::ResponseAndStart {
                    response: Response::ok(id, value),
                    subscription,
                },
                Err(error) => Handled::Response(Response::err(id, error)),
            },
            "events.unsubscribe" => match self.unsubscribe(conn.id(), params) {
                Ok(()) => Handled::Response(Response::ok(id, json!({}))),
                Err(error) => Handled::Response(Response::err(id, error)),
            },
            "backup.create" => {
                let kind = match params.get("kind") {
                    None | Some(Value::Null) => BackupKind::Manual,
                    Some(Value::String(value)) if value == "manual" => BackupKind::Manual,
                    Some(Value::String(value)) if value == "auto" => BackupKind::Auto,
                    Some(_) => {
                        return Handled::Response(Response::err(
                            id,
                            RpcError::invalid_request("kind must be \"manual\" or \"auto\""),
                        ))
                    }
                };
                if self.shared.active_backups.load(Ordering::SeqCst) > 0 {
                    return Handled::Response(Response::err(
                        id,
                        RpcError::new(ErrorCode::Busy, "backup already in progress"),
                    ));
                }
                match self.start_backup_job(kind, Some(conn.clone()), Some(id.to_string()), true) {
                    Ok(()) => Handled::Deferred,
                    Err(error) => Handled::Response(Response::err(id, error)),
                }
            }
            "backup.list" => match list_backups(&self.root) {
                Ok(backups) => Handled::Response(Response::ok(id, json!({ "backups": backups }))),
                Err(error) => Handled::Response(Response::err(
                    id,
                    RpcError::new(ErrorCode::Internal, format!("list backups: {error}")),
                )),
            },
            "backup.verify" => {
                let backup_id = match params.get("backupId").and_then(Value::as_str) {
                    Some(value) if !value.is_empty() => value.to_string(),
                    _ => {
                        return Handled::Response(Response::err(
                            id,
                            RpcError::invalid_request("backupId must be a non-empty string"),
                        ))
                    }
                };
                match self.start_verify_job(backup_id, conn.clone(), id.to_string()) {
                    Ok(()) => Handled::Deferred,
                    Err(error) => Handled::Response(Response::err(id, error)),
                }
            }
            "runtime.prepareUpgrade" => {
                let target_version = match params.get("targetVersion") {
                    None | Some(Value::Null) => self.shared.runtime_version.clone(),
                    Some(Value::String(value)) if !value.trim().is_empty() => value.clone(),
                    Some(_) => {
                        return Handled::Response(Response::err(
                            id,
                            RpcError::invalid_request("targetVersion must be a non-empty string"),
                        ))
                    }
                };
                let grace_ms = match params.get("graceMs") {
                    None | Some(Value::Null) => 0i64,
                    Some(value) => match value.as_i64() {
                        Some(ms) if (0..=86_400_000).contains(&ms) => ms,
                        _ => {
                            return Handled::Response(Response::err(
                                id,
                                RpcError::invalid_request(
                                    "graceMs must be an integer in 0..=86400000",
                                ),
                            ))
                        }
                    },
                };
                // This request itself counts as one active mutation.
                let busy = self.shared.active_mutations.load(Ordering::SeqCst) > 1
                    || self.shared.active_backups.load(Ordering::SeqCst) > 0
                    || self
                        .supervisor
                        .as_ref()
                        .map(|s| s.active_count() > 0)
                        .unwrap_or(false)
                    || self.shared.active_processes.load(Ordering::SeqCst) > 0
                    || self.shared.active_subscriptions.load(Ordering::SeqCst) > 0
                    || self.has_active_process_rows()
                    || self.has_active_task_work();
                if busy {
                    if grace_ms > 0 && self.pending_upgrade.is_none() {
                        let now = now_ms();
                        let mut drain_error: Option<RpcError> = None;
                        let deadline_at_ms = now + grace_ms;
                        let result = self.commit_write(Actor::runtime(), now, |tx| {
                            let mut events = Vec::new();
                            match crate::collab::begin_upgrade_pauses(
                                tx,
                                now,
                                grace_ms,
                                &mut events,
                            ) {
                                Ok(paused) => Ok((paused, events)),
                                Err(error) => {
                                    drain_error = Some(error);
                                    Err(StoreError::Invalid("upgrade drain rejected".into()))
                                }
                            }
                        });
                        match result {
                            Ok((paused_swarms, records)) => {
                                self.pending_upgrade = Some(PendingUpgradeDrain {
                                    target_version,
                                    grace_ms,
                                    deadline_at_ms,
                                    paused_swarms: paused_swarms.clone(),
                                });
                                let checkpoint = NewEvent::new(
                                    "upgrade.drain_started",
                                    json!({
                                        "graceMs": grace_ms,
                                        "deadlineAtMs": deadline_at_ms,
                                        "pausedSwarmIds": paused_swarms,
                                    }),
                                );
                                let _ = self.commit_event(Actor::runtime(), checkpoint, now);
                                let _ = records;
                                return Handled::Response(Response::ok(
                                    id,
                                    json!({
                                        "accepted": true,
                                        "phase": "draining",
                                        "graceMs": grace_ms,
                                        "deadlineAtMs": deadline_at_ms,
                                        "pausedSwarmIds": paused_swarms,
                                    }),
                                ));
                            }
                            Err(_) => {
                                if let Some(error) = drain_error {
                                    return Handled::Response(Response::err(id, error));
                                }
                                return Handled::Response(Response::err(
                                    id,
                                    RpcError::new(ErrorCode::Internal, "upgrade drain failed"),
                                ));
                            }
                        }
                    }
                    return Handled::Response(Response::err(
                        id,
                        RpcError::new(ErrorCode::Busy, "runtime is not idle for upgrade"),
                    ));
                }
                match self.start_upgrade_job(
                    target_version,
                    Some(conn.clone()),
                    Some(id.to_string()),
                ) {
                    Ok(()) => Handled::Deferred,
                    Err(error) => Handled::Response(Response::err(id, error)),
                }
            }
            "runtime.upgradeStatus" => {
                let state = read_upgrade_state(&self.root).ok().flatten();
                let draining = self.pending_upgrade.as_ref().map(|pending| {
                    json!({
                        "phase": "draining",
                        "targetVersion": pending.target_version,
                        "graceMs": pending.grace_ms,
                        "deadlineAtMs": pending.deadline_at_ms,
                        "pausedSwarmIds": pending.paused_swarms,
                    })
                });
                Handled::Response(Response::ok(
                    id,
                    json!({
                        "state": state.map(|state| state.to_json()),
                        "drain": draining,
                    }),
                ))
            }
            "swarm.launchWorkers" => match self.launch_team_workers(params) {
                Ok(value) => Handled::Response(Response::ok(id, value)),
                Err(error) => Handled::Response(Response::err(id, error)),
            },
            "worker.spawn" => match self.start_worker_spawn(Some((conn, id)), params) {
                Ok(()) => Handled::Deferred,
                Err(error) => Handled::Response(Response::err(id, error)),
            },
            "worker.stop" => match self.start_worker_stop(conn, id, params) {
                Ok(()) => Handled::Deferred,
                Err(error) => Handled::Response(Response::err(id, error)),
            },
            "broker.request" => match self.start_broker_request(conn, id, params) {
                Ok(BrokerRequestStart::Deferred) => Handled::Deferred,
                Ok(BrokerRequestStart::Immediate(value)) => {
                    Handled::Response(Response::ok(id, value))
                }
                Err(error) => Handled::Response(Response::err(id, error)),
            },
            "worker.diagnose" => match self.worker_diagnose(params) {
                Ok(value) => Handled::Response(Response::ok(id, value)),
                Err(error) => Handled::Response(Response::err(id, error)),
            },
            "worker.repairStaleBindings" => match self.repair_stale_bindings(params) {
                Ok(value) => Handled::Response(Response::ok(id, value)),
                Err(error) => Handled::Response(Response::err(id, error)),
            },
            "model.route" => match self.model_route(params) {
                Ok(value) => Handled::Response(Response::ok(id, value)),
                Err(error) => Handled::Response(Response::err(id, error)),
            },
            "model.request" => match self.start_model_request(conn, id, params) {
                Ok(()) => Handled::Deferred,
                Err(error) => Handled::Response(Response::err(id, error)),
            },
            _ if crate::collab::is_read_method(method) => {
                match crate::collab::query(self.store().connection(), &self.root, method, params) {
                    Ok(value) => Handled::Response(Response::ok(id, value)),
                    Err(error) => Handled::Response(Response::err(id, error)),
                }
            }
            _ if crate::collab::is_write_method(method) => {
                let mut ipc_pause;
                let params = if method == "swarm.pause" {
                    ipc_pause = params.clone();
                    if let Some(obj) = ipc_pause.as_object_mut() { obj.remove("_dashboard"); }
                    &ipc_pause
                } else { params };
                match self.run_collab_write(method, params) {
                    Ok(value) => Handled::Response(Response::ok(id, value)),
                    Err(error) => Handled::Response(Response::err(id, error)),
                }
            }
            _ if crate::remote::is_remote_method(method) => match self.run_remote(method, params) {
                Ok(value) => Handled::Response(Response::ok(id, value)),
                Err(error) => Handled::Response(Response::err(id, error)),
            },
            _ if crate::memory::is_memory_method(method) => {
                match self.run_collab_write(method, params) {
                    Ok(value) => Handled::Response(Response::ok(id, value)),
                    Err(error) => Handled::Response(Response::err(id, error)),
                }
            }
            _ if crate::delivery::is_read_method(method) => {
                match crate::delivery::query(self.store().connection(), method, params) {
                    Ok(value) => Handled::Response(Response::ok(id, value)),
                    Err(error) => Handled::Response(Response::err(id, error)),
                }
            }
            _ if crate::delivery::is_write_method(method) => {
                match self.run_delivery_write(method, params) {
                    Ok(value) => Handled::Response(Response::ok(id, value)),
                    Err(error) => Handled::Response(Response::err(id, error)),
                }
            }
            _ => Handled::Response(Response::err(
                id,
                RpcError::new(ErrorCode::NotFound, format!("method not found: {method}")),
            )),
        }
    }

    fn subscribe(
        &mut self,
        conn: &ConnectionHandle,
        params: &Value,
    ) -> Result<(Value, SubscriptionHandle), RpcError> {
        let (after_seq, kinds) = parse_subscribe_params(params)?;
        let head = self
            .store()
            .last_event_seq()
            .map_err(|e| RpcError::new(ErrorCode::Internal, format!("subscribe failed: {e}")))?;
        self.next_subscription_id += 1;
        let subscription_id = format!("s-{}", self.next_subscription_id);
        let initial_cursor = after_seq.unwrap_or(head);
        let handle = SubscriptionHandle::new(
            subscription_id.clone(),
            conn.clone(),
            self.subscription_limits,
            initial_cursor,
            self.shared.clone(),
        );

        let mut replay_failed = false;
        if let Some(after) = after_seq {
            let filters = kinds.as_deref();
            let mut cursor = after;
            'replay: loop {
                let batch = self
                    .store()
                    .events_after(cursor, filters, 256)
                    .map_err(|e| {
                        RpcError::new(ErrorCode::Internal, format!("subscribe replay failed: {e}"))
                    })?;
                if batch.is_empty() {
                    break;
                }
                let batch_len = batch.len();
                for record in batch {
                    cursor = record.seq;
                    let frame = EventFrame {
                        subscription_id: subscription_id.clone(),
                        seq: record.seq,
                        event_id: record.event_id,
                        occurred_at_ms: record.occurred_at_ms,
                        kind: record.kind,
                        payload: record.payload,
                    };
                    if handle.push_replay(frame) != PushOutcome::Ok {
                        replay_failed = true;
                        break 'replay;
                    }
                    if cursor >= head {
                        break 'replay;
                    }
                }
                if batch_len < 256 || cursor >= head {
                    break;
                }
            }
        }

        if !replay_failed {
            handle.push_boundary(head);
            self.subscriptions.insert(
                subscription_id.clone(),
                SubscriptionEntry {
                    conn_id: conn.id(),
                    filters: kinds.clone().unwrap_or_default(),
                    handle: handle.clone(),
                },
            );
            self.shared
                .active_subscriptions
                .fetch_add(1, Ordering::SeqCst);
        }

        Ok((
            json!({
                "subscriptionId": subscription_id,
                "replayThroughSeq": head,
            }),
            handle,
        ))
    }

    fn unsubscribe(&mut self, _conn_id: u64, params: &Value) -> Result<(), RpcError> {
        let object = params
            .as_object()
            .ok_or_else(|| RpcError::invalid_request("params must be an object"))?;
        let subscription_id = object
            .get("subscriptionId")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_request("subscriptionId must be a string"))?;
        if let Some(entry) = self.subscriptions.remove(subscription_id) {
            entry.handle.stop();
            decrement_by(&self.shared.active_subscriptions, 1);
            return Ok(());
        }
        Err(RpcError::new(ErrorCode::NotFound, "subscription not found"))
    }

    fn start_backup_job(
        &mut self,
        kind: BackupKind,
        conn: Option<ConnectionHandle>,
        request_id: Option<String>,
        mutating: bool,
    ) -> Result<(), RpcError> {
        self.next_job_id = self.next_job_id.wrapping_add(1);
        let job_id = self.next_job_id;
        let cancel = Arc::new(AtomicBool::new(false));
        let pending = PendingJob {
            conn_id: conn.as_ref().map(|c| c.id()),
            conn,
            request_id,
            cancel: Some(cancel.clone()),
            backup: true,
            mutating,
        };
        self.pending_jobs.insert(job_id, pending);
        self.shared.active_backups.fetch_add(1, Ordering::SeqCst);
        if let Err(error) = self.commit_event(
            Actor::runtime(),
            NewEvent::new("backup.started", json!({ "kind": kind.as_str() })),
            now_ms(),
        ) {
            self.pending_jobs.remove(&job_id);
            decrement_by(&self.shared.active_backups, 1);
            return Err(RpcError::new(ErrorCode::Internal, error));
        }

        let root = self.root.clone();
        let tx = self.engine_tx.clone();
        let schema_version = self.shared.schema_version;
        let runtime_version = self.shared.runtime_version.clone();
        let backup_keep = self.backup_keep;
        let cancel_flag = cancel.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("swarm-backup-{job_id}"))
            .spawn(move || {
                let start_ms = now_ms();
                let outcome = match create_backup_with_cancel(
                    &root,
                    kind,
                    start_ms,
                    &runtime_version,
                    schema_version,
                    &|| cancel_flag.load(Ordering::SeqCst),
                ) {
                    Ok(summary) => {
                        let _ = prune_backups(&root, backup_keep, now_ms());
                        let manifest = std::fs::read_to_string(crate::backup::manifest_path(
                            &root,
                            &summary.id,
                        ))
                        .ok()
                        .and_then(|text| {
                            serde_json::from_str::<crate::backup::Manifest>(&text).ok()
                        });
                        let (object_count, database_bytes) = manifest
                            .map(|m| (m.objects.len(), m.database.size))
                            .unwrap_or((0, 0));
                        JobOutcome::Backup {
                            result: Ok(BackupJobSuccess {
                                summary,
                                object_count,
                                database_bytes,
                            }),
                        }
                    }
                    Err(crate::backup::BackupError::Cancelled) => JobOutcome::Backup {
                        result: Err(RpcError::new(ErrorCode::Cancelled, "backup cancelled")),
                    },
                    Err(error) => JobOutcome::Backup {
                        result: Err(RpcError::new(
                            ErrorCode::Internal,
                            format!("backup failed: {error}"),
                        )),
                    },
                };
                let _ = tx.send(EngineMsg::CompleteJob { job_id, outcome });
            });
        if let Err(error) = spawned {
            self.pending_jobs.remove(&job_id);
            decrement_by(&self.shared.active_backups, 1);
            let _ = self.commit_event(
                Actor::runtime(),
                NewEvent::new(
                    "backup.failed",
                    json!({ "message": format!("failed to start backup worker: {error}") }),
                ),
                now_ms(),
            );
            return Err(RpcError::new(
                ErrorCode::Internal,
                format!("failed to start backup worker: {error}"),
            ));
        }
        Ok(())
    }

    fn start_verify_job(
        &mut self,
        backup_id: String,
        conn: ConnectionHandle,
        request_id: String,
    ) -> Result<(), RpcError> {
        self.next_job_id = self.next_job_id.wrapping_add(1);
        let job_id = self.next_job_id;
        let pending = PendingJob {
            conn_id: Some(conn.id()),
            conn: Some(conn),
            request_id: Some(request_id),
            cancel: None,
            backup: false,
            mutating: false,
        };
        self.pending_jobs.insert(job_id, pending);
        let root = self.root.clone();
        let tx = self.engine_tx.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("swarm-verify-{job_id}"))
            .spawn(move || {
                let result = verify_backup(&root, &backup_id).map_err(|error| match error {
                    crate::backup::BackupError::NotFound(m) => {
                        RpcError::new(ErrorCode::NotFound, m)
                    }
                    crate::backup::BackupError::Invalid(m) => RpcError::invalid_request(m),
                    other => RpcError::new(
                        ErrorCode::Internal,
                        format!("backup verify failed: {other}"),
                    ),
                });
                let outcome = JobOutcome::Verify { result };
                let _ = tx.send(EngineMsg::CompleteJob { job_id, outcome });
            });
        if let Err(error) = spawned {
            self.pending_jobs.remove(&job_id);
            return Err(RpcError::new(
                ErrorCode::Internal,
                format!("failed to start verify worker: {error}"),
            ));
        }
        Ok(())
    }

    fn has_active_process_rows(&self) -> bool {
        let count: Result<i64, _> = self.store().connection().query_row(
            "SELECT COUNT(*) FROM supervised_processes WHERE state IN ('starting','running')",
            [],
            |row| row.get(0),
        );
        matches!(count, Ok(n) if n > 0)
    }

    fn has_active_task_work(&self) -> bool {
        let conn = self.store().connection();
        let active_leases: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM task_leases WHERE status='active'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        let active_writers: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM task_writers WHERE ended_at_ms IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        active_leases > 0 || active_writers > 0
    }

    fn idle_for_upgrade(&self) -> bool {
        self.shared.active_mutations.load(Ordering::SeqCst) <= 1
            && self.shared.active_backups.load(Ordering::SeqCst) == 0
            && self
                .supervisor
                .as_ref()
                .map(|s| s.active_count() == 0)
                .unwrap_or(true)
            && self.shared.active_processes.load(Ordering::SeqCst) == 0
            && !self.has_active_process_rows()
            && !self.has_active_task_work()
    }

    fn advance_upgrade_drain(&mut self) {
        let Some(pending) = self.pending_upgrade.as_ref() else {
            return;
        };
        let busy = self.has_active_task_work()
            || self
                .supervisor
                .as_ref()
                .map(|s| s.active_count() > 0)
                .unwrap_or(false)
            || self.shared.active_processes.load(Ordering::SeqCst) > 0
            || self.has_active_process_rows()
            || self.shared.active_backups.load(Ordering::SeqCst) > 0;
        let now = now_ms();
        if busy {
            if now >= pending.deadline_at_ms {
                let paused_swarms = pending.paused_swarms.clone();
                let event = NewEvent::new(
                    "upgrade.drain_timeout",
                    json!({
                        "targetVersion": pending.target_version,
                        "graceMs": pending.grace_ms,
                        "deadlineAtMs": pending.deadline_at_ms,
                    }),
                );
                let mut resume_events = Vec::new();
                let result = self.commit_write(Actor::runtime(), now, |tx| {
                    crate::collab::cancel_upgrade_pauses(
                        tx,
                        &paused_swarms,
                        now,
                        &mut resume_events,
                    )
                    .map_err(|_| StoreError::Invalid("upgrade drain resume rejected".into()))?;
                    Ok(((), resume_events))
                });
                let _ = result;
                let _ = self.commit_event(Actor::runtime(), event, now);
                self.pending_upgrade = None;
            }
            return;
        }
        let Some(pending) = self.pending_upgrade.take() else {
            return;
        };
        let checkpoint = NewEvent::new(
            "upgrade.checkpoint_recorded",
            json!({
                "targetVersion": pending.target_version,
                "graceMs": pending.grace_ms,
                "pausedSwarmIds": pending.paused_swarms,
                "activeLeases": 0,
                "activeWriters": 0,
                "activeProcesses": 0,
            }),
        );
        let _ = self.commit_event(Actor::runtime(), checkpoint, now);
        if let Err(error) = self.start_upgrade_job(pending.target_version.clone(), None, None) {
            self.log.warn(
                "upgrade.drain_prepare_failed",
                json!({ "error": error.message }),
            );
        }
    }

    fn maybe_auto_adopt_upgrade(&mut self) {
        if !self.upgrade_auto_adopt
            || self.upgrade_check_interval.is_zero()
            || self.pending_upgrade.is_some()
            || self.last_upgrade_check.elapsed() < self.upgrade_check_interval
        {
            return;
        }
        self.last_upgrade_check = Instant::now();
        if read_upgrade_state(&self.root).ok().flatten().is_some() {
            return;
        }
        let candidate = self
            .upgrade_binary
            .clone()
            .or_else(|| std::env::current_exe().ok());
        let Some(candidate) = candidate else {
            return;
        };
        let Ok(Some(target_version)) = probe_newer_binary(&candidate, &self.shared.runtime_version)
        else {
            return;
        };
        if !self.idle_for_upgrade() {
            return;
        }
        let now = now_ms();
        match prepare_upgrade(
            &self.root,
            &target_version,
            true,
            now,
            &self.shared.runtime_version,
            self.shared.schema_version,
        ) {
            Ok(state) => {
                let event = NewEvent::new(
                    "upgrade.adopted_idle",
                    json!({
                        "fromRuntimeVersion": self.shared.runtime_version,
                        "targetRuntimeVersion": state.target_runtime_version,
                        "backupId": state.pre_upgrade_backup_id,
                        "binary": candidate.display().to_string(),
                    }),
                );
                let _ = self.commit_event(Actor::runtime(), event, now);
                self.shared.start_draining();
                self.signal.request(None, EXIT_UPGRADE_RESTART);
            }
            Err(error) => {
                self.log.warn(
                    "upgrade.auto_adopt_failed",
                    json!({ "error": error.to_string() }),
                );
            }
        }
    }

    fn handle_process_journal(&mut self, op: ProcessJournalOp) -> Result<(), String> {
        let now = now_ms();
        match op {
            ProcessJournalOp::Starting(record) => {
                let id = record.id;
                let owner_kind = record.owner_kind;
                let owner_id = record.owner_id;
                let spec_json = record.spec_json;
                let started_at_ms = record.started_at_ms;
                let event = NewEvent::new(
                    "process.starting",
                    json!({
                        "processId": id,
                        "ownerKind": owner_kind,
                        "ownerId": owner_id,
                    }),
                );
                self.commit_write(Actor::runtime(), now, move |tx| {
                    tx.execute(
                        "INSERT INTO supervised_processes(id,owner_kind,owner_id,spec_json,state,started_at_ms)
                         SELECT ?1,?2,?3,?4,'starting',?5 WHERE ?2!='swarm_member' OR (
                           EXISTS(SELECT 1 FROM swarm_members m JOIN swarms s ON m.swarm_id=s.id
                                  WHERE m.id=?3 AND m.status!='stopped' AND s.state IN ('running','created'))
                           AND NOT EXISTS(SELECT 1 FROM supervised_processes WHERE owner_kind=?2
                                          AND owner_id=?3 AND state IN ('starting','running')))",
                        params![id, owner_kind, owner_id, spec_json, started_at_ms],
                    )?;
                    if tx.changes() != 1 {
                        return Err(StoreError::Invalid("supervised worker spawn no longer authorized: member or swarm stopped, paused, or already has a worker".into()));
                    }
                    Ok(((), vec![event]))
                })
                .map(|_| ())
            }
            ProcessJournalOp::Running { id, pid, boot_key } => {
                let event =
                    NewEvent::new("process.started", json!({ "processId": id, "pid": pid }));
                self.commit_write(Actor::runtime(), now, move |tx| {
                    tx.execute(
                        "UPDATE supervised_processes SET pid=?1, boot_key=?2, state='running' WHERE id=?3",
                        params![pid as i64, boot_key, id],
                    )?;
                    // Publish ownership with the journal transition, not in the
                    // asynchronous spawn reply (a short-lived child may already exit).
                    tx.execute(
                        "UPDATE swarm_members SET process_id=?1, updated_at_ms=?2 WHERE id=(
                            SELECT owner_id FROM supervised_processes WHERE id=?1 AND owner_kind='swarm_member')",
                        params![id, now],
                    )?;
                    Ok(((), vec![event]))
                })
                .map(|_| ())
            }
            ProcessJournalOp::Finished {
                id,
                state,
                exit,
                ended_at_ms,
            } => {
                let kind = match state {
                    ProcessState::Exited => "process.exited",
                    ProcessState::Stopped => "process.stopped",
                    ProcessState::Failed => "process.failed",
                    ProcessState::Unknown => "process.recovered_orphaned",
                    ProcessState::Starting | ProcessState::Running => "process.finished",
                };
                let exit_json = serde_json::to_string(&exit).ok();
                let event = NewEvent::new(
                    kind,
                    json!({
                        "processId": id,
                        "state": state.as_str(),
                        "exit": exit,
                    }),
                );
                self.commit_write(Actor::runtime(), now, move |tx| {
                    tx.execute(
                        "UPDATE supervised_processes SET state=?1, ended_at_ms=?2, exit_json=?3 WHERE id=?4",
                        params![state.as_str(), ended_at_ms, exit_json, id],
                    )?;
                    clear_worker_binding(tx, &id, now)?;
                    Ok(((), vec![event]))
                })
                .map(|_| ())
            }
            ProcessJournalOp::Orphaned(record) => {
                let id = record.id;
                let previous_state = record.state.as_str();
                let pid = record.pid;
                let event = NewEvent::new(
                    "process.recovered_orphaned",
                    json!({
                        "processId": id,
                        "pid": pid,
                        "previousState": previous_state,
                    }),
                );
                self.commit_write(Actor::runtime(), now, move |tx| {
                    tx.execute(
                        "UPDATE supervised_processes SET state='unknown' WHERE id=?1",
                        params![id],
                    )?;
                    clear_worker_binding(tx, &id, now)?;
                    Ok(((), vec![event]))
                })
                .map(|_| ())
            }
        }
    }

    fn start_upgrade_job(
        &mut self,
        target_version: String,
        conn: Option<ConnectionHandle>,
        request_id: Option<String>,
    ) -> Result<(), RpcError> {
        self.next_job_id = self.next_job_id.wrapping_add(1);
        let job_id = self.next_job_id;
        let conn_id = conn.as_ref().map(|connection| connection.id());
        let mutating = request_id.is_some();
        let pending = PendingJob {
            conn_id,
            conn,
            request_id,
            cancel: None,
            backup: false,
            mutating,
        };
        self.pending_jobs.insert(job_id, pending);
        let root = self.root.clone();
        let tx = self.engine_tx.clone();
        let runtime_version = self.shared.runtime_version.clone();
        let schema_version = self.shared.schema_version;
        let spawned = std::thread::Builder::new()
            .name(format!("swarm-upgrade-{job_id}"))
            .spawn(move || {
                let result = prepare_upgrade(
                    &root,
                    &target_version,
                    true,
                    now_ms(),
                    &runtime_version,
                    schema_version,
                )
                .map_err(|error| match error {
                    crate::upgrade::UpgradeError::Busy => {
                        RpcError::new(ErrorCode::Busy, "runtime is not idle for upgrade")
                    }
                    crate::upgrade::UpgradeError::Invalid(message) => {
                        RpcError::invalid_request(message)
                    }
                    other => RpcError::new(
                        ErrorCode::Internal,
                        format!("prepare upgrade failed: {other}"),
                    ),
                });
                let outcome = JobOutcome::PrepareUpgrade { result };
                let _ = tx.send(EngineMsg::CompleteJob { job_id, outcome });
            });
        if let Err(error) = spawned {
            self.pending_jobs.remove(&job_id);
            return Err(RpcError::new(
                ErrorCode::Internal,
                format!("failed to start upgrade worker: {error}"),
            ));
        }
        Ok(())
    }

    fn complete_job(&mut self, job_id: u64, outcome: JobOutcome) {
        let Some(pending) = self.pending_jobs.remove(&job_id) else {
            return;
        };
        if pending.backup {
            decrement_by(&self.shared.active_backups, 1);
        }
        if let (Some(conn_id), Some(request_id)) = (pending.conn_id, pending.request_id.as_ref()) {
            self.active.remove(&(conn_id, request_id.clone()));
        }
        let mut shutdown_for_upgrade = false;
        let internal_spawn = pending.request_id.is_none() && matches!(&outcome, JobOutcome::SpawnWorker { .. });

        match outcome {
            JobOutcome::Backup { result } => {
                let response = match result {
                    Ok(success) => {
                        let id = success.summary.id.clone();
                        let kind = success.summary.kind;
                        let completed = NewEvent::new(
                            "backup.completed",
                            json!({
                                "backupId": id,
                                "objectCount": success.object_count,
                                "databaseBytes": success.database_bytes,
                                "kind": kind,
                            }),
                        );
                        if let Err(error) = self.commit_event(Actor::runtime(), completed, now_ms())
                        {
                            self.log
                                .warn("backup.completed_event_failed", json!({ "error": error }));
                        }
                        self.shared.set_last_backup(Some(LastBackupInfo {
                            id: id.clone(),
                            at_ms: now_ms(),
                            ok: true,
                        }));
                        pending.request_id.as_ref().map(|request_id| {
                            Response::ok(
                                request_id.clone(),
                                json!({
                                    "backupId": id,
                                    "objectCount": success.object_count,
                                    "databaseBytes": success.database_bytes,
                                }),
                            )
                        })
                    }
                    Err(error) => {
                        let failed = NewEvent::new(
                            "backup.failed",
                            json!({
                                "code": error.code.as_str(),
                                "message": error.message,
                            }),
                        );
                        if let Err(emit_error) =
                            self.commit_event(Actor::runtime(), failed, now_ms())
                        {
                            self.log
                                .warn("backup.failed_event_failed", json!({ "error": emit_error }));
                        }
                        self.shared.set_last_backup(Some(LastBackupInfo {
                            id: format!("failed-{job_id}"),
                            at_ms: now_ms(),
                            ok: false,
                        }));
                        pending
                            .request_id
                            .as_ref()
                            .map(|request_id| Response::err(request_id.clone(), error))
                    }
                };
                if let (Some(conn), Some(request_id), Some(response)) =
                    (pending.conn.as_ref(), pending.request_id.as_ref(), response)
                {
                    let _ = conn.respond_by_id(request_id, response);
                }
            }
            JobOutcome::Verify { result } => {
                let response = match result {
                    Ok(report) => json!({
                        "ok": report.ok,
                        "errors": report.errors,
                        "checkedObjects": report.checked_objects,
                        "databaseOk": report.database_ok,
                    }),
                    Err(error) => {
                        if let Some(conn) = pending.conn.as_ref() {
                            if let Some(request_id) = pending.request_id.as_ref() {
                                let _ = conn.respond_by_id(
                                    request_id,
                                    Response::err(request_id.clone(), error),
                                );
                            }
                        }
                        Value::Null
                    }
                };
                if !response.is_null() {
                    if let (Some(conn), Some(request_id)) =
                        (pending.conn.as_ref(), pending.request_id.as_ref())
                    {
                        let _ = conn
                            .respond_by_id(request_id, Response::ok(request_id.clone(), response));
                    }
                }
            }
            JobOutcome::PrepareUpgrade { result } => match result {
                Ok(_state) => {
                    if let (Some(conn), Some(request_id)) =
                        (pending.conn.as_ref(), pending.request_id.as_ref())
                    {
                        let _ = conn.respond_by_id(
                            request_id,
                            Response::ok(request_id.clone(), json!({ "accepted": true })),
                        );
                    }
                    shutdown_for_upgrade = true;
                }
                Err(error) => {
                    if let (Some(conn), Some(request_id)) =
                        (pending.conn.as_ref(), pending.request_id.as_ref())
                    {
                        let _ = conn
                            .respond_by_id(request_id, Response::err(request_id.clone(), error));
                    }
                }
            },
            JobOutcome::SpawnWorker { swarm_id, member_id, result } => match result {
                Ok(success) => {
                    let process_id = success.id;
                    let pid = success.pid;
                    let event = NewEvent::new(
                        "member.worker_started",
                        json!({
                            "swarmId": swarm_id,
                            "memberId": member_id,
                            "processId": process_id,
                            "pid": pid,
                        }),
                    );
                    let updated = self.commit_event(Actor::runtime(), event, now_ms());
                    let response = match updated {
                        Ok(_) => Response::ok(
                            pending.request_id.clone().unwrap_or_default(),
                            json!({ "memberId": member_id, "processId": process_id, "pid": pid }),
                        ),
                        Err(error) => Response::err(
                            pending.request_id.clone().unwrap_or_default(),
                            RpcError::new(ErrorCode::Internal, error),
                        ),
                    };
                    if let (Some(conn), Some(request_id)) =
                        (pending.conn.as_ref(), pending.request_id.as_ref())
                    {
                        let _ = conn.respond_by_id(request_id, response);
                    }
                }
                Err(error) => {
                    if let (Some(conn), Some(request_id)) =
                        (pending.conn.as_ref(), pending.request_id.as_ref())
                    {
                        let _ = conn
                            .respond_by_id(request_id, Response::err(request_id.clone(), error));
                    } else {
                        let _ = self.commit_event(Actor::runtime(), NewEvent::new(
                            "member.worker_resume_failed",
                            json!({"swarmId":swarm_id,"memberId":member_id,
                                "reason":"worker restart failed; check worker.list and run swarm launch"}),
                        ), now_ms());
                    }
                }
            },
            JobOutcome::StopWorker { result } => match result {
                Ok(success) => {
                    let outcome = match success.outcome {
                        StopOutcome::Exited => "exited",
                        StopOutcome::Signaled => "signaled",
                        StopOutcome::Killed => "killed",
                    };
                    let event = NewEvent::new(
                        "member.worker_stopped",
                        json!({
                            "swarmId": success.swarm_id,
                            "memberId": success.member_id,
                            "processId": success.process_id,
                            "outcome": outcome,
                        }),
                    );
                    let _ = self.commit_event(Actor::runtime(), event, now_ms());
                    if let (Some(conn), Some(request_id)) =
                        (pending.conn.as_ref(), pending.request_id.as_ref())
                    {
                        let _ = conn.respond_by_id(
                            request_id,
                            Response::ok(
                                request_id.clone(),
                                json!({
                                    "memberId": success.member_id,
                                    "processId": success.process_id,
                                    "stopped": true,
                                    "outcome": outcome,
                                }),
                            ),
                        );
                    }
                }
                Err(error) => {
                    if let (Some(conn), Some(request_id)) =
                        (pending.conn.as_ref(), pending.request_id.as_ref())
                    {
                        let _ = conn
                            .respond_by_id(request_id, Response::err(request_id.clone(), error));
                    }
                }
            },
            JobOutcome::BrokerHttp { meta, result } => match result {
                Ok(reply) => {
                    let result_json = json!({
                        "status": reply.status,
                        "contentType": reply.content_type,
                        "attempts": reply.attempts,
                    })
                    .to_string();
                    let mut events = vec![NewEvent::new(
                        "broker.completed",
                        json!({
                            "actionId": meta.action_id,
                            "swarmId": meta.swarm_id,
                            "taskId": meta.task_id,
                            "secretName": meta.secret_name,
                            "host": meta.host,
                            "method": meta.method,
                            "status": reply.status,
                            "attempts": reply.attempts,
                        }),
                    )];
                    if !reply.retried_statuses.is_empty() {
                        events.push(NewEvent::new(
                            "broker.rate_limited",
                            json!({
                                "actionId": meta.action_id,
                                "swarmId": meta.swarm_id,
                                "taskId": meta.task_id,
                                "secretName": meta.secret_name,
                                "host": meta.host,
                                "retriedStatuses": reply.retried_statuses,
                                "attempts": reply.attempts,
                                "finalStatus": reply.status,
                            }),
                        ));
                    }
                    let action_id = meta.action_id.clone();
                    let now = now_ms();
                    let _ = self.commit_write(Actor::runtime(), now, move |tx| {
                        tx.execute(
                            "UPDATE action_ledger SET state='succeeded', result_json=?1, updated_at_ms=?2 WHERE id=?3",
                            params![result_json, now, action_id],
                        )?;
                        Ok(((), events))
                    });
                    if let (Some(conn), Some(request_id)) =
                        (pending.conn.as_ref(), pending.request_id.as_ref())
                    {
                        let _ = conn.respond_by_id(
                            request_id,
                            Response::ok(
                                request_id.clone(),
                                json!({
                                    "ok": true,
                                    "actionId": meta.action_id,
                                    "status": reply.status,
                                    "contentType": reply.content_type,
                                    "body": reply.body,
                                    "attempts": reply.attempts,
                                }),
                            ),
                        );
                    }
                }
                Err(error) => {
                    let message = error.message.clone();
                    let event = NewEvent::new(
                        "broker.failed",
                        json!({
                            "actionId": meta.action_id,
                            "swarmId": meta.swarm_id,
                            "taskId": meta.task_id,
                            "secretName": meta.secret_name,
                            "host": meta.host,
                            "message": message,
                        }),
                    );
                    let action_id = meta.action_id.clone();
                    let now = now_ms();
                    let _ = self.commit_write(Actor::runtime(), now, move |tx| {
                        tx.execute(
                            "UPDATE action_ledger SET state='unknown', result_json=?1, updated_at_ms=?2 WHERE id=?3",
                            params![json!({ "error": message, "outcome": "unknown" }).to_string(), now, action_id],
                        )?;
                        Ok(((), vec![event]))
                    });
                    if let (Some(conn), Some(request_id)) =
                        (pending.conn.as_ref(), pending.request_id.as_ref())
                    {
                        let _ = conn
                            .respond_by_id(request_id, Response::err(request_id.clone(), error));
                    }
                }
            },
            JobOutcome::ModelResponse { meta, result } => {
                self.model_reservations
                    .retain(|reservation| reservation.job_id != job_id);
                let pricing = meta.pricing;
                let mut usage_and_cost: Option<(crate::model_proxy::TokenUsage, f64)> = None;
                let mut usage_missing_reason: Option<String> = None;
                let checked = match result {
                    Ok(reply) => {
                        let mut missing_error = None;
                        if let Some(pricing) = pricing {
                            if reply.status == 200 {
                                match crate::model_proxy::parse_sse_usage(reply.body.as_bytes()) {
                                    Ok(usage) => {
                                        usage_and_cost = Some((usage, pricing.cost_cny(usage)));
                                    }
                                    Err(error) => {
                                        usage_missing_reason = Some(error.message.clone());
                                        missing_error = Some(RpcError::with_details(
                                            ErrorCode::Conflict,
                                            "model usage missing in upstream response",
                                            json!({ "usageMissing": true }),
                                        ));
                                    }
                                }
                            }
                        }
                        if let Some(error) = missing_error {
                            Err(error)
                        } else {
                            let response = json!({
                                "status": reply.status,
                                "contentType": reply.content_type,
                                "body": reply.body,
                            });
                            let fits = serde_json::to_vec(&response)
                                .map(|bytes| bytes.len().saturating_add(256) <= self.max_frame_bytes)
                                .unwrap_or(false);
                            if fits {
                                Ok((reply, response))
                            } else {
                                Err(RpcError::new(
                                    ErrorCode::Conflict,
                                    "model response exceeds the IPC frame limit",
                                ))
                            }
                        }
                    }
                    Err(error) => Err(error),
                };
                if usage_missing_reason.is_some() {
                    let reason = usage_missing_reason.unwrap_or_default();
                    let meta_event = NewEvent::new(
                        "model.usage_missing",
                        json!({
                            "actionId": meta.action_id,
                            "swarmId": meta.swarm_id,
                            "taskId": meta.task_id,
                            "memberId": meta.member_id,
                            "host": meta.host,
                            "model": meta.model,
                            "reason": reason,
                        }),
                    );
                    let action_id = meta.action_id.clone();
                    let swarm_id = meta.swarm_id.clone();
                    let task_id = meta.task_id.clone();
                    let now = now_ms();
                    let error = RpcError::with_details(
                        ErrorCode::Conflict,
                        "model usage missing in upstream response; request stopped without billing",
                        json!({ "usageMissing": true }),
                    );
                    let _ = self.commit_write(Actor::runtime(), now, move |tx| {
                        tx.execute(
                            "UPDATE action_ledger SET state='failed', result_json=?1, updated_at_ms=?2 WHERE id=?3",
                            params![
                                json!({
                                    "errorCode": "Conflict",
                                    "outcome": "usage_missing",
                                    "reason": reason,
                                })
                                .to_string(),
                                now,
                                action_id
                            ],
                        )?;
                        let task_status: Option<String> = tx
                            .query_row(
                                "SELECT status FROM tasks WHERE id=?1 AND swarm_id=?2",
                                params![task_id, swarm_id],
                                |r| r.get(0),
                            )
                            .optional()
                            .map_err(|e| StoreError::Invalid(format!("model task lookup: {e}")))?;
                        if let Some(task_status) = task_status {
                            if matches!(
                                task_status.as_str(),
                                "assigned" | "in_progress" | "blocked" | "review"
                            ) {
                                let holder: Option<String> = tx
                                    .query_row(
                                        "SELECT member_id FROM task_leases WHERE task_id=?1 AND status='active'",
                                        params![task_id],
                                        |r| r.get(0),
                                    )
                                    .optional()
                                    .map_err(|e| {
                                        StoreError::Invalid(format!("model lease lookup: {e}"))
                                    })?;
                                tx.execute(
                                    "UPDATE task_leases SET status='revoked', ended_at_ms=?1 \
                                     WHERE task_id=?2 AND status='active'",
                                    params![now, task_id],
                                )
                                .map_err(|e| {
                                    StoreError::Invalid(format!("model lease revoke: {e}"))
                                })?;
                                tx.execute(
                                    "UPDATE tasks SET status='paused', assignee_member_id=NULL, \
                                     lease_id=NULL, updated_at_ms=?1 WHERE id=?2",
                                    params![now, task_id],
                                )
                                .map_err(|e| {
                                    StoreError::Invalid(format!("model task pause: {e}"))
                                })?;
                                if let Some(holder) = holder {
                                    tx.execute(
                                        "UPDATE swarm_members SET status='idle', updated_at_ms=?1 \
                                         WHERE id=?2 AND status='busy'",
                                        params![now, holder],
                                    )
                                    .map_err(|e| {
                                        StoreError::Invalid(format!("model member idle: {e}"))
                                    })?;
                                }
                            }
                        }
                        Ok(((), vec![meta_event]))
                    });
                    if let (Some(conn), Some(request_id)) =
                        (pending.conn.as_ref(), pending.request_id.as_ref())
                    {
                        let _ = conn
                            .respond_by_id(request_id, Response::err(request_id.clone(), error));
                    }
                } else {
                    match checked {
                        Ok((reply, response)) => {
                            let mut result_value = json!({
                                "status": reply.status,
                                "contentType": reply.content_type,
                                "bodyBytes": reply.body_bytes,
                            });
                            let mut completed = json!({
                                "actionId": meta.action_id,
                                "swarmId": meta.swarm_id,
                                "taskId": meta.task_id,
                                "memberId": meta.member_id,
                                "host": meta.host,
                                "model": meta.model,
                                "status": reply.status,
                                "bodyBytes": reply.body_bytes,
                            });
                            if let Some((usage, cost_cny)) = usage_and_cost {
                                result_value["inputTokens"] = json!(usage.input_tokens);
                                result_value["outputTokens"] = json!(usage.output_tokens);
                                result_value["costCny"] = json!(cost_cny);
                                completed["inputTokens"] = json!(usage.input_tokens);
                                completed["outputTokens"] = json!(usage.output_tokens);
                                completed["costCny"] = json!(cost_cny);
                            }
                            let result_json = result_value.to_string();
                            let event = NewEvent::new("model.request_completed", completed);
                            let action_id = meta.action_id.clone();
                            let charge_swarm = meta.swarm_id.clone();
                            let charge_member = meta.member_id.clone();
                            let charge_task = meta.task_id.clone();
                            let charge_model = meta.model.clone();
                            let now = now_ms();
                            let commit_result =
                                self.commit_write(Actor::runtime(), now, |tx| {
                                    let mut events = vec![event];
                                    if reply.status == 200 {
                                        crate::collab::direct::consumed(
                                            tx, &meta, &reply.body, now, &mut events,
                                        )?;
                                    }
                                    if let Some((usage, cost_cny)) = usage_and_cost {
                                        let charge_events = charge_model_usage(
                                            tx,
                                            &charge_swarm,
                                            &charge_member,
                                            &charge_task,
                                            &charge_model,
                                            usage,
                                            cost_cny,
                                            now,
                                        )?;
                                        events.extend(charge_events);
                                    }
                                    tx.execute(
                                        "UPDATE action_ledger SET state='succeeded', result_json=?1, updated_at_ms=?2 WHERE id=?3",
                                        params![result_json, now, action_id],
                                    )?;
                                    Ok(((), events))
                                });
                            if let (Some(conn), Some(request_id)) =
                                (pending.conn.as_ref(), pending.request_id.as_ref())
                            {
                                match commit_result {
                                    Ok(_) => {
                                        let mut body = response;
                                        body["actionId"] = json!(meta.action_id);
                                        let _ = conn.respond_by_id(
                                            request_id,
                                            Response::ok(request_id.clone(), body),
                                        );
                                    }
                                    Err(error) => {
                                        let _ = conn.respond_by_id(
                                            request_id,
                                            Response::err(
                                                request_id.clone(),
                                                RpcError::new(
                                                    ErrorCode::Internal,
                                                    format!(
                                                        "model usage could not be recorded: {error}"
                                                    ),
                                                ),
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                        Err(error) => {
                            let event = NewEvent::new(
                                "model.request_failed",
                                json!({
                                    "actionId": meta.action_id,
                                    "swarmId": meta.swarm_id,
                                    "taskId": meta.task_id,
                                    "memberId": meta.member_id,
                                    "host": meta.host,
                                    "model": meta.model,
                                }),
                            );
                            let action_id = meta.action_id.clone();
                            let now = now_ms();
                            let _ = self.commit_write(Actor::runtime(), now, move |tx| {
                                tx.execute(
                                    "UPDATE action_ledger SET state='unknown', result_json=?1, updated_at_ms=?2 WHERE id=?3",
                                    params![json!({ "errorCode": format!("{:?}", error.code), "outcome": "unknown" }).to_string(), now, action_id],
                                )?;
                                Ok(((), vec![event]))
                            });
                            if let (Some(conn), Some(request_id)) =
                                (pending.conn.as_ref(), pending.request_id.as_ref())
                            {
                                let _ = conn.respond_by_id(
                                    request_id,
                                    Response::err(request_id.clone(), error),
                                );
                            }
                        }
                    }
                }
            }
        }

        if pending.mutating {
            self.shared.mutation_finished();
        }
        if pending.request_id.is_some() || internal_spawn {
            self.shared.request_finished();
        }
        if shutdown_for_upgrade {
            self.shared.start_draining();
            self.signal.request(None, EXIT_UPGRADE_RESTART);
        }
    }

    fn sweep_expired_leases(&mut self) -> Result<usize, String> {
        let now = now_ms();
        let mut rpc_error: Option<RpcError> = None;
        let mut count = 0usize;
        let root_path = self.root.path().to_path_buf();
        let started_at = self.started_at_ms;
        let mut worker_restarts: Vec<(String, String, PathBuf, Vec<String>, PathBuf)> = Vec::new();
        let result = self
            .store_mut()
            .write_tx_with_events(Actor::runtime(), now, |tx| {
                let mut events = Vec::new();
                crate::memory::sweep_due(tx, now, &mut events)
                    .map_err(|e| StoreError::Invalid(format!("memory sweep: {e}")))?;
                crate::remote::sweep_remote_nodes(tx, now, &mut events)
                    .map_err(|e| StoreError::Invalid(format!("remote sweep: {e}")))?;
                match crate::collab::sweep_expired_leases(tx, now, &mut events) {
                    Ok(()) => match crate::collab::sweep_expired_messages(tx, now, &mut events) {
                        Ok(()) => {
                            match crate::collab::sweep_expired_delegations(tx, now, &mut events) {
                                Ok(()) => {
                                    match crate::collab::sweep_stalled_tasks(tx, now, &mut events) {
                                        Ok(()) => {
                                            match crate::collab::sweep_pending_pauses(
                                                tx,
                                                now,
                                                &mut events,
                                            ) {
                                                Ok(()) => {
                                                    match crate::collab::sweep_infrastructure_blocks(tx, now, &mut events) {
                                                        Ok(()) => match auto_restart_candidates(tx, &root_path, now, started_at, &mut events) {
                                                            Ok(candidates) => {
                                                                worker_restarts = candidates;
                                                                count = events
                                                                    .iter()
                                                                    .filter(|e| e.kind == "lease.expired")
                                                                    .count();
                                                                Ok(((), events))
                                                            }
                                                            Err(error) => Err(StoreError::Invalid(format!("worker restart sweep: {error}"))),
                                                        },
                                                        Err(error) => {
                                                            rpc_error = Some(error);
                                                            Err(StoreError::Invalid(
                                                                "infrastructure retry sweep rejected".into(),
                                                            ))
                                                        }
                                                    }
                                                }
                                                Err(error) => {
                                                    rpc_error = Some(error);
                                                    Err(StoreError::Invalid(
                                                        "pause sweep rejected".into(),
                                                    ))
                                                }
                                            }
                                        }
                                        Err(error) => {
                                            rpc_error = Some(error);
                                            Err(StoreError::Invalid("stall sweep rejected".into()))
                                        }
                                    }
                                }
                                Err(error) => {
                                    rpc_error = Some(error);
                                    Err(StoreError::Invalid("delegation sweep rejected".into()))
                                }
                            }
                        }
                        Err(error) => {
                            rpc_error = Some(error);
                            Err(StoreError::Invalid("message sweep rejected".into()))
                        }
                    },
                    Err(error) => {
                        rpc_error = Some(error);
                        Err(StoreError::Invalid("lease sweep rejected".into()))
                    }
                }
            });
        match result {
            Ok((_, records)) => {
                self.broadcast(&records);
                for (swarm_id, member_id, program, args, cwd) in worker_restarts {
                    if let Err(error) = self.start_supervision_spawn(swarm_id, member_id, program, args, cwd) {
                        self.log.warn("member.worker_auto_restart_failed", json!({ "error": error }));
                    }
                }
                self.enforce_pause_deadlines()?;
                Ok(count)
            }
            Err(error) => Err(rpc_error
                .map(|e| e.message)
                .unwrap_or_else(|| error.to_string())),
        }
    }

    fn enforce_pause_deadlines(&self) -> Result<(), String> {
        let due: Vec<String> = {
            let mut stmt = self.store().connection().prepare(
                "SELECT p.id FROM supervised_processes p JOIN swarm_members m ON m.id=p.owner_id
                 JOIN swarms s ON s.id=m.swarm_id WHERE p.owner_kind='swarm_member' AND p.state='running'
                 AND (s.state IN ('paused','cancelled','failed') OR
                 (s.state='pause_requested' AND COALESCE(s.pause_deadline_at_ms,0)<=?1))"
            ).map_err(|e| format!("pause worker scan: {e}"))?;
            let rows = stmt
                .query_map(params![now_ms()], |r| r.get(0))
                .map_err(|e| format!("pause worker scan: {e}"))?
                .collect::<Result<Vec<String>, _>>()
                .map_err(|e| format!("pause worker scan: {e}"))?;
            rows
        };
        let Some(supervisor) = &self.supervisor else {
            return Ok(());
        };
        for id in due {
            if let Err(error) = supervisor.force_stop_now(&id) {
                eprintln!("tango-swarm: force-stop paused worker {id}: {error}");
            }
        }
        Ok(())
    }

    fn process_integration_queue(&mut self) -> Result<usize, String> {
        let swarm_ids: Vec<String> = {
            let mut stmt = self
                .store()
                .connection()
                .prepare("SELECT DISTINCT swarm_id FROM integration_queue WHERE status='queued'")
                .map_err(|e| format!("integration queue scan: {e}"))?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| format!("integration queue scan: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("integration queue scan: {e}"))?;
            rows
        };
        let mut processed = 0usize;
        for swarm_id in swarm_ids {
            let now = now_ms();
            let root = self.root.clone();
            let mut rpc_error: Option<RpcError> = None;
            let mut batch = 0usize;
            let result = self
                .store_mut()
                .write_tx_with_events(Actor::runtime(), now, |tx| {
                    match crate::delivery::handle(
                        tx,
                        &root,
                        "integration.process",
                        &json!({ "swarmId": swarm_id }),
                        now,
                    ) {
                        Ok((value, events)) => {
                            batch = value.get("processed").and_then(Value::as_u64).unwrap_or(0)
                                as usize;
                            Ok(((), events))
                        }
                        Err(error) => {
                            rpc_error = Some(error);
                            Err(StoreError::Invalid("integration rejected".into()))
                        }
                    }
                });
            match result {
                Ok((_, records)) => {
                    processed += batch;
                    self.broadcast(&records);
                }
                Err(error) => {
                    let _ = rpc_error
                        .map(|e| e.message)
                        .unwrap_or_else(|| error.to_string());
                }
            }
        }
        Ok(processed)
    }

    fn schedule_fair_share(&mut self) -> Result<usize, String> {
        let limit: i64 = self
            .store()
            .meta_get("global_max_concurrency")
            .map_err(|e| e.to_string())?
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(0);
        let local_quota_limited: bool = [
            "local_cpu_quota",
            "local_memory_mb_quota",
            "local_gpu_quota",
        ]
        .iter()
        .filter_map(|key| self.store().meta_get(key).ok().flatten())
        .filter_map(|value| value.parse::<i64>().ok())
        .any(|value| value > 0);
        if limit <= 0 && !local_quota_limited {
            return Ok(0);
        }
        let active: i64 = self
            .store()
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM task_leases WHERE status='active'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| format!("active lease count: {e}"))?;
        if limit > 0 && active >= limit {
            return Ok(0);
        }
        let swarms: Vec<String> = {
            let mut stmt = self
                .store()
                .connection()
                .prepare(
                    "SELECT s.id FROM swarms s \
                     WHERE s.state IN ('running','created') \
                       AND EXISTS(SELECT 1 FROM tasks t WHERE t.swarm_id=s.id AND t.status IN ('pending','ready','rework')) \
                     ORDER BY (SELECT COUNT(*) FROM task_leases l WHERE l.swarm_id=s.id AND l.status='active') ASC, \
                              s.spent_cny ASC, s.created_at_ms ASC, s.id ASC",
                )
                .map_err(|e| format!("fair scheduler scan: {e}"))?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| format!("fair scheduler scan: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("fair scheduler scan: {e}"))?;
            rows
        };
        if swarms.is_empty() {
            return Ok(0);
        }
        let now = now_ms();
        let mut rpc_error: Option<RpcError> = None;
        let result = self
            .store_mut()
            .write_tx_with_events(Actor::runtime(), now, |tx| {
                let mut events = Vec::new();
                for swarm_id in &swarms {
                    if let Err(error) =
                        crate::collab::schedule_swarm_fair(tx, swarm_id, now, &mut events)
                    {
                        rpc_error = Some(error);
                        return Err(StoreError::Invalid("fair scheduling rejected".into()));
                    }
                }
                Ok(((), events))
            });
        match result {
            Ok((_, records)) => {
                let granted = records
                    .iter()
                    .filter(|record| record.kind == "lease.granted")
                    .count();
                self.broadcast(&records);
                Ok(granted)
            }
            Err(error) => Err(rpc_error
                .map(|e| e.message)
                .unwrap_or_else(|| error.to_string())),
        }
    }

    fn archive_completed_swarms(&mut self) -> Result<usize, String> {
        let completed: Vec<String> = {
            let mut stmt = self
                .store()
                .connection()
                .prepare("SELECT id FROM swarms WHERE state='completed' ORDER BY updated_at_ms ASC, id ASC")
                .map_err(|e| format!("archive scan: {e}"))?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| format!("archive scan: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("archive scan: {e}"))?;
            rows
        };
        let mut archived = 0usize;
        for swarm_id in completed {
            if crate::archive::archive_path(&self.root, &swarm_id).exists() {
                continue;
            }
            let doc = match crate::archive::build_archive(self.store().connection(), &swarm_id) {
                Ok(doc) => doc,
                Err(_) => continue,
            };
            let archive_digests: Vec<String> = doc["deliverables"]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .filter_map(|d| d["digest"].as_str())
                        .filter(|digest| crate::objects::is_valid_digest(digest))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if crate::archive::write_archive(&self.root, &swarm_id, &doc).is_err() {
                continue;
            }
            let now = now_ms();
            let record = crate::retrospective::record_after_archive(
                &self.root,
                self.store().connection(),
                &doc,
                now,
            )
            .ok();
            let mut event_pairs: Vec<(String, Value)> = vec![(
                "swarm.archived".into(),
                json!({
                    "swarmId": swarm_id,
                    "archiveId": swarm_id,
                    "schemaVersion": 1,
                }),
            )];
            if let Some(record) = &record {
                event_pairs.push((
                    "retrospective.generated".into(),
                    json!({
                        "retrospectiveId": record.retrospective["retrospectiveId"],
                        "swarmId": swarm_id,
                        "teamId": record.retrospective["teamId"],
                        "confidence": record.retrospective["confidence"],
                        "evidenceSufficiency": record.retrospective["evidenceSufficiency"],
                        "completedTasks": record.retrospective["metrics"]["tasksCompleted"],
                        "averageAttempts": record.retrospective["metrics"]["averageAttempts"],
                        "firstPassRate": record.retrospective["metrics"]["firstPassRate"],
                        "canInferCausality": false,
                    }),
                ));
                event_pairs.extend(record.events.clone());
            }
            let archive_owner = swarm_id.clone();
            let outcome =
                self.store_mut()
                    .write_tx_with_events(Actor::runtime(), now, move |tx| {
                        for digest in &archive_digests {
                            tx.execute(
                                "INSERT OR REPLACE INTO object_refs(owner_kind,owner_id,role,digest,created_at_ms) \
                                 SELECT 'archive',?1,'deliverable',?2,?3 \
                                 WHERE EXISTS(SELECT 1 FROM objects WHERE digest=?2)",
                                params![archive_owner, digest, now],
                            )?;
                        }
                        let events = event_pairs
                            .into_iter()
                            .map(|(kind, payload)| NewEvent::new(kind, payload))
                            .collect();
                        Ok(((), events))
                    });
            if let Ok((_, records)) = outcome {
                self.broadcast(&records);
                archived += 1;
            }
        }
        Ok(archived)
    }

    fn dashboard_call(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        if method == "runtime.status" || method == "swarm.get" || method == "swarm.list" {
            return match method {
                "runtime.status" => self.status(),
                "swarm.list" => {
                    crate::collab::query(self.store().connection(), &self.root, method, params)
                }
                _ => crate::collab::query(self.store().connection(), &self.root, method, params),
            };
        }
        if crate::collab::is_read_method(method) {
            return crate::collab::query(self.store().connection(), &self.root, method, params);
        }
        if crate::delivery::is_read_method(method) {
            return crate::delivery::query(self.store().connection(), method, params);
        }
        if crate::collab::is_write_method(method) {
            if self.shared.is_draining() {
                return Err(RpcError::new(
                    ErrorCode::ShuttingDown,
                    "runtime is shutting down",
                ));
            }
            if method == "swarm.pause" {
                let mut p = params.clone();
                if let Some(obj) = p.as_object_mut() {
                    obj.insert("_dashboard".into(), json!(true));
                    obj.insert("source".into(), json!("dashboard"));
                    obj.insert("requestedBy".into(), json!("dashboard-user"));
                    obj.remove("sessionId");
                }
                return self.run_collab_write(method, &p);
            }
            return self.run_collab_write(method, params);
        }
        if crate::delivery::is_write_method(method) {
            if self.shared.is_draining() {
                return Err(RpcError::new(
                    ErrorCode::ShuttingDown,
                    "runtime is shutting down",
                ));
            }
            return self.run_delivery_write(method, params);
        }
        Err(RpcError::new(
            ErrorCode::NotFound,
            format!("method not allowed from dashboard: {method}"),
        ))
    }

    fn run_remote(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        if crate::remote::is_read_method(method) {
            return crate::remote::query(self.store().connection(), method, params);
        }
        self.run_collab_write(method, params)
    }

    fn run_collab_write(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        let now = now_ms();
        let policy = self.risk_policy.clone();
        let root = self.root.clone();
        let mut rpc_error: Option<RpcError> = None;
        let mut restore = Vec::new();
        let result = self
            .store_mut()
            .write_tx_with_events(Actor::runtime(), now, |tx| {
                let outcome = if crate::remote::is_write_method(method) {
                    crate::remote::handle_scoped(tx, &root, method, params, now, &policy)
                } else if crate::memory::is_memory_method(method) {
                    crate::memory::handle(tx, &root, method, params, now)
                } else {
                    crate::reports::write(tx, &root, method, params, now, &policy)
                };
                match outcome {
                    Ok((value, events)) => {
                        for event in events.iter().filter(|e| e.kind == "swarm.resumed") {
                            let Some(sid) = event.payload["swarmId"].as_str() else { continue };
                            restore.extend(resumable_workers(tx, &root, sid)?);
                        }
                        Ok((value, events))
                    }
                    Err(error) => {
                        rpc_error = Some(error);
                        Err(StoreError::Invalid("collaboration rejected".into()))
                    }
                }
            });
        match result {
            Ok((mut value, records)) => {
                self.broadcast(&records);
                // The journal needs the engine thread, so queue these jobs only
                // after commit and never wait for child startup on this thread.
                if !restore.is_empty() {
                    let mut starting = Vec::new();
                    let mut failed = Vec::new();
                    for worker in restore {
                        if self.shared.is_draining() || !self.shared.try_start_request() {
                            failed.push(worker["memberId"].clone());
                            continue;
                        }
                        self.shared.mutation_started();
                        match self.start_worker_spawn(None, &worker) {
                            Ok(()) => starting.push(worker["memberId"].clone()),
                            Err(_) => {
                                self.shared.mutation_finished();
                                self.shared.request_finished();
                                failed.push(worker["memberId"].clone());
                            }
                        }
                    }
                    value["workersStarting"] = json!(starting);
                    value["workersFailed"] = json!(failed);
                }
                if matches!(method, "archive.prune" | "team.delete") {
                    let gc_now = now_ms();
                    let root_for_gc = self.root.clone();
                    let refs = crate::archive::collect_referenced_object_digests(&root_for_gc);
                    let store = self.store_mut();
                    let _ = store.write_tx(Actor::runtime(), gc_now, |tx| {
                        for (kind, owner_id, digest) in &refs {
                            tx.execute(
                                "INSERT OR REPLACE INTO object_refs(owner_kind,owner_id,role,digest,created_at_ms) \
                                 SELECT ?1,?2,'deliverable',?3,?4 \
                                 WHERE EXISTS(SELECT 1 FROM objects WHERE digest=?3)",
                                params![kind, owner_id, digest, gc_now],
                            )?;
                        }
                        Ok(((), Vec::new()))
                    });
                    let _ = crate::objects::ObjectStore::new(&root_for_gc).gc(store, gc_now, 0);
                }
                Ok(value)
            }
            Err(StoreError::Invalid(message))
                if message == "collaboration rejected" && rpc_error.is_some() =>
            {
                let error = rpc_error.unwrap_or_else(|| {
                    RpcError::new(ErrorCode::Internal, "collaboration rejected")
                });
                if method == "agent.call" {
                    // The rejected call's transaction rolled back; record the denial durably in a
                    // separate runtime transaction so unauthorized tool attempts stay auditable.
                    let object = params.as_object();
                    let field = |key: &str| {
                        object
                            .and_then(|map| map.get(key))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string()
                    };
                    let payload = json!({
                        "swarmId": field("swarmId"),
                        "memberId": field("memberId"),
                        "action": field("action"),
                        "allowed": false,
                        "code": error.code.as_str(),
                        "message": error.message,
                        "atMs": now_ms(),
                    });
                    if let Ok((_, records)) = self.store_mut().write_tx_with_events(
                        Actor::runtime(),
                        now_ms(),
                        move |_tx| Ok(((), vec![NewEvent::new("agent.denied", payload)])),
                    ) {
                        self.broadcast(&records);
                    }
                }
                Err(error)
            }
            Err(error) => Err(RpcError::new(
                ErrorCode::Internal,
                format!("collaboration failed: {error}"),
            )),
        }
    }

    /// Start supervised local implementer/tester agent loops for an existing
    /// software-delivery project. Equivalent to CLI `swarm launch` but usable by
    /// the authenticated TUI/HQ clients. Never starts arbitrary custom commands.
    fn launch_team_workers(&mut self, params: &Value) -> Result<Value, RpcError> {
        let swarm_id = params["swarmId"].as_str().filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError::invalid_request("swarmId required"))?.to_string();
        let state: Option<(String, Option<String>)> = self.store().connection().query_row(
            "SELECT state,template_id FROM swarms WHERE id=?1", params![swarm_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional().map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
        let Some((state, template)) = state else { return Err(RpcError::new(ErrorCode::NotFound, "swarm not found")); };
        if template.as_deref() != Some("software-delivery") {
            return Err(RpcError::new(ErrorCode::Conflict, "worker auto-start requires software-delivery template"));
        }
        if state != "running" {
            return Err(RpcError::new(ErrorCode::Conflict, format!("cannot start workers while swarm is {state}")));
        }
        let route = self.model_routes.get(&swarm_id).or_else(|| self.model_routes.get(""))
            .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "model route is not configured for this swarm"))?
            .0.clone();
        let secret: Option<(String,String,Option<String>)> = self.store().connection().query_row(
            "SELECT source,variable,swarm_id FROM secret_refs WHERE name=?1",
            params![route.secret_name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).optional().map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
        let Some((source, variable, scoped)) = secret else {
            return Err(RpcError::new(ErrorCode::Conflict, format!("secret reference {} not found", route.secret_name)));
        };
        if scoped.as_deref().is_some_and(|s| s != swarm_id) {
            return Err(RpcError::new(ErrorCode::Forbidden, "model secret is scoped to another swarm"));
        }
        if !matches!(crate::secrets::resolve_value(&source, &variable, &crate::secrets::default_env_file()), Ok(Some(_))) {
            return Err(RpcError::new(ErrorCode::Conflict, "model secret value is unavailable"));
        }
        if !crate::sandbox::status().available {
            return Err(RpcError::new(ErrorCode::Conflict, "OS sandbox unavailable"));
        }
        let program = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|p| p.is_absolute()).map(|p| p.join(format!("tango{}", std::env::consts::EXE_SUFFIX)))
            .find(|p| p.is_file())
            .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "tango executable not found on PATH"))?;
        let members: Vec<(String,String)> = {
            let mut stmt = self.store().connection().prepare(
                "SELECT m.id,m.role FROM swarm_members m WHERE m.swarm_id=?1 \
                 AND m.role IN ('implementer','tester') AND m.status!='stopped' AND m.node_id IS NULL \
                 ORDER BY m.created_at_ms,m.id",
            ).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
            let rows = stmt.query_map(params![swarm_id], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))
                .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?
                .collect::<Result<Vec<_>,_>>().map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
            rows
        };
        let runtime_exe = std::env::current_exe()
            .map_err(|e| RpcError::new(ErrorCode::Internal, format!("cannot locate runtime executable: {e}")))?;
        let mut started = Vec::new();
        let mut already_running = Vec::new();
        let mut failed = Vec::new();
        for (mid, _role) in members {
            let live: bool = self.store().connection().query_row(
                "SELECT EXISTS(SELECT 1 FROM supervised_processes WHERE owner_kind='swarm_member' \
                 AND owner_id=?1 AND state IN ('starting','running'))",
                params![mid], |r| r.get(0),
            ).unwrap_or(false);
            if live { already_running.push(json!(mid)); continue; }
            let args = vec!["worker".into(),"agent-loop".into(),"--root".into(),self.root.path().display().to_string(),
                "--swarm".into(),swarm_id.clone(),"--member".into(),mid.clone(),"--program".into(),program.display().to_string()];
            match self.start_supervision_spawn(swarm_id.clone(), mid.clone(), runtime_exe.clone(), args, self.root.path().to_path_buf()) {
                Ok(()) => started.push(json!(mid)),
                Err(error) => failed.push(json!({"memberId":mid,"error":error})),
            }
        }
        Ok(json!({"swarmId":swarm_id,"started":started,"alreadyRunning":already_running,"failed":failed,"model":route.model}))
    }

    fn start_supervision_spawn(
        &mut self,
        swarm_id: String,
        member_id: String,
        program_path: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
    ) -> Result<(), String> {
        let supervisor = self.supervisor.clone().ok_or("process supervisor unavailable")?;
        let mut env = Vec::new();
        for key in [
            "PATH","HOME","USER","LOGNAME","TMPDIR","TEMP","TMP","LANG","LC_ALL","SYSTEMROOT",
            "WINDIR","COMSPEC","PATHEXT","USERPROFILE","LOCALAPPDATA","APPDATA","HOMEDRIVE",
            "HOMEPATH","SYSTEMDRIVE","PROGRAMDATA","PROGRAMFILES",
        ] {
            if let Ok(value) = std::env::var(key) {
                env.push((key.to_string(), value));
            }
        }
        let spec = crate::supervisor::ProcessSpec {
            program: program_path,
            args,
            cwd,
            env,
            log_dir: self.root.path().join("logs").join("workers"),
        };
        if !self.shared.try_start_request() {
            return Err("runtime is draining".into());
        }
        self.shared.mutation_started();
        self.next_job_id = self.next_job_id.wrapping_add(1);
        let job_id = self.next_job_id;
        self.pending_jobs.insert(job_id, PendingJob {
            conn_id: None, conn: None, request_id: None, cancel: None,
            backup: false, mutating: true,
        });
        let tx = self.engine_tx.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("swarm-worker-respawn-{job_id}"))
            .spawn(move || {
                let result = supervisor.spawn("swarm_member", &member_id, spec)
                    .map_err(|error| RpcError::new(ErrorCode::Internal, format!("worker spawn failed: {error}")));
                let outcome = JobOutcome::SpawnWorker { swarm_id, member_id, result };
                let _ = tx.send(EngineMsg::CompleteJob { job_id, outcome });
            });
        if let Err(error) = spawned {
            self.pending_jobs.remove(&job_id);
            self.shared.mutation_finished();
            self.shared.request_finished();
            return Err(format!("failed to start worker respawn thread: {error}"));
        }
        Ok(())
    }

    fn start_worker_spawn(
        &mut self,
        request: Option<(&ConnectionHandle, &str)>,
        params: &Value,
    ) -> Result<(), RpcError> {
        let object = params
            .as_object()
            .ok_or_else(|| RpcError::invalid_request("params must be an object"))?;
        let swarm_id = object
            .get("swarmId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError::invalid_request("swarmId must be a non-empty string"))?
            .to_string();
        let member_id = object
            .get("memberId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError::invalid_request("memberId must be a non-empty string"))?
            .to_string();
        let member_row: Option<(Option<String>, String)> = self
            .store()
            .connection()
            .query_row(
                "SELECT process_id,status FROM swarm_members WHERE id=?1 AND swarm_id=?2",
                params![member_id, swarm_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| RpcError::new(ErrorCode::Internal, format!("worker lookup: {e}")))?;
        if self.store().connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM supervised_processes WHERE owner_kind='swarm_member' AND owner_id=?1 AND state IN ('starting','running'))",
            params![member_id], |r| r.get::<_, bool>(0)
        ).map_err(|e| RpcError::new(ErrorCode::Internal, format!("worker process lookup: {e}")))? {
            return Err(RpcError::new(ErrorCode::Conflict, "member already has a running worker process"));
        }
        let Some((_existing_process, member_status)) = member_row else {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                "member not found in swarm",
            ));
        };
        let swarm_state: String = self
            .store()
            .connection()
            .query_row(
                "SELECT state FROM swarms WHERE id=?1",
                params![swarm_id],
                |r| r.get(0),
            )
            .map_err(|e| RpcError::new(ErrorCode::Internal, format!("worker swarm lookup: {e}")))?;
        if !matches!(swarm_state.as_str(), "running" | "created") {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!("cannot spawn worker while swarm is {swarm_state}"),
            ));
        }
        if matches!(member_status.as_str(), "stopped") {
            return Err(RpcError::new(ErrorCode::Conflict, "member is stopped"));
        }
        let supervisor = self
            .supervisor
            .clone()
            .ok_or_else(|| RpcError::new(ErrorCode::Internal, "process supervisor unavailable"))?;
        let custom_program = object.get("program").and_then(Value::as_str);
        let command = object.get("command").and_then(Value::as_str);
        let program_path = match custom_program {
            Some(program) if !program.trim().is_empty() => PathBuf::from(program),
            _ => std::env::current_exe().map_err(|e| {
                RpcError::new(
                    ErrorCode::Internal,
                    format!("cannot locate runtime executable: {e}"),
                )
            })?,
        };
        let args: Vec<String> = match object.get("args") {
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| RpcError::invalid_request("args must contain only strings"))
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => {
                return Err(RpcError::invalid_request(
                    "args must be an array of strings",
                ))
            }
            None => {
                let command = command.ok_or_else(|| {
                    RpcError::invalid_request("command is required when args are not provided")
                })?;
                if command.trim().is_empty() {
                    return Err(RpcError::invalid_request("command must not be empty"));
                }
                vec![
                    "worker".to_string(),
                    "loop".to_string(),
                    "--root".to_string(),
                    self.root.path().display().to_string(),
                    "--swarm".to_string(),
                    swarm_id.clone(),
                    "--member".to_string(),
                    member_id.clone(),
                    "--command".to_string(),
                    command.to_string(),
                ]
            }
        };
        if args.is_empty() {
            return Err(RpcError::invalid_request("args must not be empty"));
        }
        let cwd = object
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.root.path().to_path_buf());
        let log_dir = self.root.path().join("logs").join("workers");
        let mut env = Vec::new();
        for key in [
            "PATH",
            "HOME",
            "USER",
            "LOGNAME",
            "TMPDIR",
            "TEMP",
            "TMP",
            "LANG",
            "LC_ALL",
            "SYSTEMROOT",
            "WINDIR",
            "COMSPEC",
            "PATHEXT",
            "USERPROFILE",
            "LOCALAPPDATA",
            "APPDATA",
            "HOMEDRIVE",
            "HOMEPATH",
            "SYSTEMDRIVE",
            "PROGRAMDATA",
            "PROGRAMFILES",
        ] {
            if let Ok(value) = std::env::var(key) {
                env.push((key.to_string(), value));
            }
        }
        let spec = crate::supervisor::ProcessSpec {
            program: program_path,
            args,
            cwd,
            env,
            log_dir,
        };
        self.next_job_id = self.next_job_id.wrapping_add(1);
        let job_id = self.next_job_id;
        self.pending_jobs.insert(
            job_id,
            PendingJob {
                conn_id: request.map(|(conn, _)| conn.id()),
                conn: request.map(|(conn, _)| conn.clone()),
                request_id: request.map(|(_, id)| id.to_string()),
                cancel: None,
                backup: false,
                mutating: true,
            },
        );
        let tx = self.engine_tx.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("swarm-worker-spawn-{job_id}"))
            .spawn(move || {
                let result = supervisor
                    .spawn("swarm_member", &member_id, spec)
                    .map_err(|error| {
                        RpcError::new(ErrorCode::Internal, format!("worker spawn failed: {error}"))
                    });
                let outcome = JobOutcome::SpawnWorker { swarm_id, member_id, result };
                let _ = tx.send(EngineMsg::CompleteJob { job_id, outcome });
            });
        if let Err(error) = spawned {
            self.pending_jobs.remove(&job_id);
            return Err(RpcError::new(
                ErrorCode::Internal,
                format!("failed to start worker spawn thread: {error}"),
            ));
        }
        Ok(())
    }

    fn start_worker_stop(
        &mut self,
        conn: &ConnectionHandle,
        request_id: &str,
        params: &Value,
    ) -> Result<(), RpcError> {
        let object = params
            .as_object()
            .ok_or_else(|| RpcError::invalid_request("params must be an object"))?;
        let member_id = object
            .get("memberId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError::invalid_request("memberId must be a non-empty string"))?
            .to_string();
        let grace_ms = object
            .get("graceMs")
            .and_then(Value::as_u64)
            .unwrap_or(5000)
            .min(MAX_SHUTDOWN_GRACE_MS);
        let row: Option<(String, Option<String>)> = self
            .store()
            .connection()
            .query_row(
                "SELECT swarm_id,process_id FROM swarm_members WHERE id=?1",
                params![member_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| RpcError::new(ErrorCode::Internal, format!("worker lookup: {e}")))?;
        let Some((swarm_id, process_id)) = row else {
            return Err(RpcError::new(ErrorCode::NotFound, "member not found"));
        };
        let process_id = process_id.ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                "member has no supervised worker process",
            )
        })?;
        let supervisor = self
            .supervisor
            .clone()
            .ok_or_else(|| RpcError::new(ErrorCode::Internal, "process supervisor unavailable"))?;
        self.next_job_id = self.next_job_id.wrapping_add(1);
        let job_id = self.next_job_id;
        self.pending_jobs.insert(
            job_id,
            PendingJob {
                conn_id: Some(conn.id()),
                conn: Some(conn.clone()),
                request_id: Some(request_id.to_string()),
                cancel: None,
                backup: false,
                mutating: true,
            },
        );
        let tx = self.engine_tx.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("swarm-worker-stop-{job_id}"))
            .spawn(move || {
                let result = supervisor
                    .stop(&process_id, Duration::from_millis(grace_ms))
                    .map(|outcome| WorkerStopSuccess {
                        swarm_id,
                        member_id,
                        process_id,
                        outcome,
                    })
                    .map_err(|error| {
                        RpcError::new(ErrorCode::Internal, format!("worker stop failed: {error}"))
                    });
                let outcome = JobOutcome::StopWorker { result };
                let _ = tx.send(EngineMsg::CompleteJob { job_id, outcome });
            });
        if let Err(error) = spawned {
            self.pending_jobs.remove(&job_id);
            return Err(RpcError::new(
                ErrorCode::Internal,
                format!("failed to start worker stop thread: {error}"),
            ));
        }
        Ok(())
    }

    fn start_broker_request(
        &mut self,
        conn: &ConnectionHandle,
        request_id: &str,
        params: &Value,
    ) -> Result<BrokerRequestStart, RpcError> {
        let object = params
            .as_object()
            .ok_or_else(|| RpcError::invalid_request("params must be an object"))?;
        let req_str = |key: &str| -> Result<String, RpcError> {
            object
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    RpcError::invalid_request(format!("{key} must be a non-empty string"))
                })
        };
        let secret_name = req_str("secretName")?;
        let url = req_str("url")?;
        let swarm_id = req_str("swarmId")?;
        let member_id = req_str("memberId")?;
        let task_id = object
            .get("taskId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let method = object
            .get("method")
            .and_then(Value::as_str)
            .map(|m| m.to_ascii_uppercase())
            .unwrap_or_else(|| "GET".to_string());
        if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
            return Err(RpcError::invalid_request("unsupported HTTP method"));
        }
        let body = object.get("body").map(|value| match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        });
        let max_attempts = match object.get("maxAttempts") {
            None | Some(Value::Null) => 3usize,
            Some(value) => value
                .as_u64()
                .filter(|n| (1..=5).contains(n))
                .ok_or_else(|| RpcError::invalid_request("maxAttempts must be between 1 and 5"))?
                as usize,
        };
        let parsed = crate::broker::parse_http_url(&url).map_err(RpcError::invalid_request)?;
        let risk = match object.get("risk") {
            None | Some(Value::Null) => "idempotent_write".to_string(),
            Some(Value::String(value)) => value.clone(),
            Some(_) => return Err(RpcError::invalid_request("risk must be a string")),
        };

        let member_caps: Option<String> = self
            .store()
            .connection()
            .query_row(
                "SELECT capabilities_json FROM swarm_members WHERE id=?1 AND swarm_id=?2",
                params![member_id, swarm_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| {
                RpcError::new(ErrorCode::Internal, format!("broker member lookup: {e}"))
            })?;
        let Some(member_caps) = member_caps else {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                "member not found in swarm",
            ));
        };
        let caps: Vec<String> = serde_json::from_str(&member_caps).unwrap_or_default();
        if !caps
            .iter()
            .any(|capability| capability == "network" || capability == "*")
        {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                "member lacks the network capability required for broker requests",
            ));
        }
        if let Some(task_id) = &task_id {
            let ok: i64 = self
                .store()
                .connection()
                .query_row(
                    "SELECT COUNT(*) FROM tasks WHERE id=?1 AND swarm_id=?2",
                    params![task_id, swarm_id],
                    |r| r.get(0),
                )
                .map_err(|e| {
                    RpcError::new(ErrorCode::Internal, format!("broker task lookup: {e}"))
                })?;
            if ok == 0 {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    "task not found in swarm",
                ));
            }
        }
        let secret_row: Option<(String, String, Option<String>, String, String, String)> = self
            .store()
            .connection()
            .query_row(
                "SELECT source,variable,swarm_id,allowed_hosts_json,inject_header,inject_format \
                 FROM secret_refs WHERE name=?1",
                params![secret_name],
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
            .map_err(|e| {
                RpcError::new(ErrorCode::Internal, format!("broker secret lookup: {e}"))
            })?;
        let Some((source, variable, scoped_swarm, hosts_json, inject_header, inject_format)) =
            secret_row
        else {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                "secret reference not found",
            ));
        };
        if let Some(scoped) = scoped_swarm {
            if scoped != swarm_id {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    "secret reference is scoped to a different swarm",
                ));
            }
        }
        let allowed_hosts: Vec<String> = serde_json::from_str(&hosts_json).unwrap_or_default();
        if allowed_hosts.is_empty() || !crate::broker::host_allowed(&allowed_hosts, &parsed) {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!(
                    "host {} is not allowed for secret {secret_name}",
                    parsed.host
                ),
            ));
        }
        let env_file = crate::secrets::default_env_file();
        match crate::secrets::resolve_value(&source, &variable, &env_file) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    "secret value is not available",
                ))
            }
            Err(error) => {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    format!("secret value unavailable: {error}"),
                ))
            }
        }

        let target_service = parsed.host_header.clone();
        // Bind an approval to an unambiguous request and credential reference, not a key alone.
        let params_digest_input = json!([
            method,
            url,
            body,
            secret_name,
            source,
            variable,
            inject_header,
            inject_format,
            max_attempts,
            params.get("leaseId"),
            params.get("fencingToken")
        ])
        .to_string();
        let params_digest = crate::objects::sha256_hex(params_digest_input.as_bytes());
        let idempotency = object
            .get("idempotencyKey")
            .and_then(Value::as_str)
            .map(str::to_string);
        let begin_params = json!({
            "actor": member_id.clone(),
            "actionKind": "broker.http",
            "risk": risk,
            "swarmId": swarm_id.clone(),
            "taskId": task_id.clone(),
            "idempotencyKey": idempotency,
            "targetService": target_service,
            "paramsDigest": params_digest,
        });
        let now = now_ms();
        let policy = self.risk_policy.clone();
        let mut rpc_error: Option<RpcError> = None;
        enum BrokerTxOutcome {
            Dispatch(String),
            Immediate(Value),
            Rejected(RpcError),
        }
        let tx_result = self.commit_write(Actor::runtime(), now, |tx| {
            let (begin_value, events) =
                match crate::collab::begin_action(tx, &begin_params, now, &policy) {
                    Ok(result) => result,
                    Err(error) => {
                        rpc_error = Some(error);
                        return Err(StoreError::Invalid("broker action rejected".into()));
                    }
                };
            let duplicate = begin_value
                .get("duplicate")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let action_id = begin_value
                .get("actionId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if duplicate {
                if begin_value.get("actionKind").and_then(Value::as_str) != Some("broker.http") {
                    rpc_error = Some(RpcError::new(
                        ErrorCode::Conflict,
                        "idempotency key already belongs to a different action",
                    ));
                    return Err(StoreError::Invalid("broker action rejected".into()));
                }
                let state = begin_value
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                return match state {
                    "denied" => {
                        rpc_error = Some(RpcError::with_details(
                            ErrorCode::Conflict,
                            "broker action denied by risk policy",
                            json!({ "actionId": action_id, "state": "denied", "denied": true }),
                        ));
                        Err(StoreError::Invalid("broker action rejected".into()))
                    }
                    "succeeded" => {
                        let mut response = serde_json::Map::new();
                        response.insert("ok".into(), json!(true));
                        response.insert("actionId".into(), json!(action_id));
                        response.insert("duplicate".into(), json!(true));
                        response.insert("state".into(), json!("succeeded"));
                        if let Value::Object(result) = begin_value
                            .get("result")
                            .cloned()
                            .unwrap_or_else(|| json!({}))
                        {
                            for (key, value) in result {
                                response.insert(key, value);
                            }
                        }
                        Ok((
                            BrokerTxOutcome::Immediate(Value::Object(response)),
                            Vec::new(),
                        ))
                    }
                    "failed" | "unknown" | "compensated" => {
                        rpc_error = Some(RpcError::with_details(
                            ErrorCode::Conflict,
                            format!("broker action already ended in state {state}"),
                            json!({ "actionId": action_id, "state": state, "duplicate": true }),
                        ));
                        Err(StoreError::Invalid("broker action rejected".into()))
                    }
                    "dispatched" => {
                        rpc_error = Some(RpcError::with_details(
                            ErrorCode::Conflict,
                            "broker action is already in progress",
                            json!({
                                "actionId": action_id,
                                "state": "dispatched",
                                "duplicate": true,
                            }),
                        ));
                        Err(StoreError::Invalid("broker action rejected".into()))
                    }
                    "intended" => {
                        if let Some(approval_id) = begin_value
                            .get("approvalId")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                        {
                            let approval_status = begin_value
                                .get("approvalStatus")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if approval_status != "approved" {
                                rpc_error = Some(RpcError::with_details(
                                    ErrorCode::Conflict,
                                    if approval_status == "denied" {
                                        "broker action approval was denied"
                                    } else {
                                        "broker action requires approval"
                                    },
                                    json!({
                                        "actionId": action_id,
                                        "state": "intended",
                                        "requiresApproval": approval_status != "denied",
                                        "approvalId": approval_id,
                                        "approvalStatus": approval_status,
                                    }),
                                ));
                                return Err(StoreError::Invalid("broker action rejected".into()));
                            }
                        } else if begin_value.get("authorization").and_then(Value::as_str)
                            != Some("authorized")
                        {
                            rpc_error = Some(RpcError::new(
                                ErrorCode::Conflict,
                                "broker action is not authorized",
                            ));
                            return Err(StoreError::Invalid("broker action rejected".into()));
                        }
                        if let Err(error) = crate::collab::validate_broker_lease(
                            tx,
                            params,
                            &swarm_id,
                            &member_id,
                            task_id.as_deref(),
                            now,
                        ) {
                            rpc_error = Some(error);
                            return Err(StoreError::Invalid("broker action rejected".into()));
                        }
                        tx.execute(
                            "UPDATE action_ledger SET state='dispatched', updated_at_ms=?1 WHERE id=?2",
                            params![now, action_id],
                        )
                        .map_err(|error| {
                            StoreError::Invalid(format!("broker action dispatch update: {error}"))
                        })?;
                        Ok((BrokerTxOutcome::Dispatch(action_id), Vec::new()))
                    }
                    _ => {
                        rpc_error = Some(RpcError::with_details(
                            ErrorCode::Conflict,
                            format!("broker action in unexpected state {state}"),
                            json!({
                                "actionId": action_id,
                                "state": state,
                                "duplicate": true,
                            }),
                        ));
                        Err(StoreError::Invalid("broker action rejected".into()))
                    }
                };
            }
            if begin_value.get("denied").and_then(Value::as_bool) == Some(true) {
                let rule = begin_value.get("policyRule").cloned().unwrap_or(Value::Null);
                return Ok((
                    BrokerTxOutcome::Rejected(RpcError::with_details(
                        ErrorCode::Conflict,
                        "broker action denied by risk policy",
                        json!({
                            "actionId": action_id,
                            "state": "denied",
                            "denied": true,
                            "policyRule": rule,
                        }),
                    )),
                    events,
                ));
            }
            if begin_value.get("requiresApproval").and_then(Value::as_bool) == Some(true) {
                let approval_id = begin_value.get("approvalId").cloned().unwrap_or(Value::Null);
                let rule = begin_value.get("policyRule").cloned().unwrap_or(Value::Null);
                return Ok((
                    BrokerTxOutcome::Rejected(RpcError::with_details(
                        ErrorCode::Conflict,
                        "broker action requires approval",
                        json!({
                            "actionId": action_id,
                            "state": "intended",
                            "requiresApproval": true,
                            "approvalId": approval_id,
                            "policyRule": rule,
                        }),
                    )),
                    events,
                ));
            }
            if let Err(error) = crate::collab::validate_broker_lease(
                tx,
                params,
                &swarm_id,
                &member_id,
                task_id.as_deref(),
                now,
            ) {
                rpc_error = Some(error);
                return Err(StoreError::Invalid("broker action rejected".into()));
            }
            tx.execute(
                "UPDATE action_ledger SET state='dispatched', updated_at_ms=?1 WHERE id=?2",
                params![now, action_id],
            )
            .map_err(|error| {
                StoreError::Invalid(format!("broker action dispatch update: {error}"))
            })?;
            Ok((BrokerTxOutcome::Dispatch(action_id), events))
        });
        let action_id = match tx_result {
            Ok((BrokerTxOutcome::Dispatch(action_id), _records)) => action_id,
            Ok((BrokerTxOutcome::Immediate(value), _records)) => {
                return Ok(BrokerRequestStart::Immediate(value))
            }
            Ok((BrokerTxOutcome::Rejected(error), _records)) => return Err(error),
            Err(error) => {
                if let Some(rpc_error) = rpc_error {
                    return Err(rpc_error);
                }
                return Err(RpcError::new(
                    ErrorCode::Internal,
                    format!("broker action transaction failed: {error}"),
                ));
            }
        };

        self.next_job_id = self.next_job_id.wrapping_add(1);
        let job_id = self.next_job_id;
        self.pending_jobs.insert(
            job_id,
            PendingJob {
                conn_id: Some(conn.id()),
                conn: Some(conn.clone()),
                request_id: Some(request_id.to_string()),
                cancel: None,
                backup: false,
                mutating: true,
            },
        );
        let tx = self.engine_tx.clone();
        let meta = BrokerJobMeta {
            action_id: action_id.clone(),
            swarm_id,
            task_id,
            member_id,
            secret_name,
            method,
            host: parsed.host_header.clone(),
        };
        let spawn_result = std::thread::Builder::new()
            .name(format!("swarm-broker-{job_id}"))
            .spawn(move || {
                let result = (|| -> Result<BrokerReply, RpcError> {
                    let value = crate::secrets::resolve_value(&source, &variable, &env_file)
                        .map_err(|error| {
                            RpcError::new(
                                ErrorCode::Conflict,
                                format!("secret unavailable: {error}"),
                            )
                        })?
                        .ok_or_else(|| {
                            RpcError::new(ErrorCode::Conflict, "secret value unavailable")
                        })?;
                    let request = crate::broker::HttpRequest {
                        url: &url,
                        method: &meta.method,
                        body: body.as_deref(),
                        header_name: &inject_header,
                        header_format: &inject_format,
                        secret_value: &value,
                    };
                    let mut attempts = 0usize;
                    let mut retried_statuses = Vec::new();
                    let reply = loop {
                        attempts += 1;
                        let reply = crate::broker::perform_http(&request).map_err(|error| {
                            RpcError::new(
                                ErrorCode::Internal,
                                format!("broker request failed: {error}"),
                            )
                        })?;
                        if matches!(reply.status, 429 | 503) && attempts < max_attempts {
                            retried_statuses.push(reply.status);
                            let delay_ms = reply
                                .retry_after_ms
                                .unwrap_or((attempts as u64).saturating_mul(50))
                                .min(5000);
                            std::thread::sleep(Duration::from_millis(delay_ms));
                            continue;
                        }
                        break reply;
                    };
                    Ok(BrokerReply {
                        status: reply.status,
                        content_type: reply.content_type,
                        body: reply.body,
                        attempts,
                        retried_statuses,
                    })
                })();
                let outcome = JobOutcome::BrokerHttp { meta, result };
                let _ = tx.send(EngineMsg::CompleteJob { job_id, outcome });
            });
        if let Err(error) = spawn_result {
            self.pending_jobs.remove(&job_id);
            let message = format!("failed to start broker worker: {error}");
            let action_for_fail = action_id.clone();
            let failure = message.clone();
            let now = now_ms();
            let _ = self.commit_write(Actor::runtime(), now, move |tx| {
                tx.execute(
                    "UPDATE action_ledger SET state='failed', result_json=?1, updated_at_ms=?2 WHERE id=?3",
                    params![json!({ "error": failure }).to_string(), now, action_for_fail],
                )?;
                Ok(((), Vec::new()))
            });
            return Err(RpcError::new(ErrorCode::Internal, message));
        }
        Ok(BrokerRequestStart::Deferred)
    }

    // Refresh only this ID from the daemon's own trusted config. Neither an IPC
    // caller nor a worker can supply an endpoint, price, or credential here.
    fn worker_diagnose(&mut self, params: &Value) -> Result<Value, RpcError> {
        let swarm_id = params["swarmId"].as_str().filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError::invalid_request("swarmId required"))?;
        let live = self.supervisor.as_ref().map(|s| s.list()).unwrap_or_default();
        let conn = self.store().connection();
        let state: Option<String> = conn.query_row(
            "SELECT state FROM swarms WHERE id=?1", params![swarm_id], |r| r.get(0),
        ).optional().map_err(|e| RpcError::new(ErrorCode::Internal, format!("swarm lookup: {e}")))?;
        let Some(state) = state else { return Err(RpcError::new(ErrorCode::NotFound, "swarm not found")); };
        let template: Option<String> = conn.query_row(
            "SELECT template_id FROM swarms WHERE id=?1", params![swarm_id], |r| r.get(0),
        ).optional().map_err(|err| RpcError::new(ErrorCode::Internal, err.to_string()))?.flatten();
        let now = now_ms();
        let mut stmt = conn.prepare(
            "SELECT id,name,role,status,process_id,last_heartbeat_ms FROM swarm_members \
             WHERE swarm_id=?1 ORDER BY created_at_ms,id",
        ).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
        let rows = stmt.query_map(params![swarm_id], |r| Ok((
            r.get::<_,String>(0)?, r.get::<_,String>(1)?, r.get::<_,String>(2)?,
            r.get::<_,String>(3)?, r.get::<_,Option<String>>(4)?, r.get::<_,Option<i64>>(5)?,
        ))).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?
          .collect::<Result<Vec<_>,_>>().map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
        let mut members = Vec::new();
        let mut actions = std::collections::BTreeSet::new();
        for (mid, name, role, status, process_id, heartbeat) in rows {
            let mut issues = Vec::new();
            let mut issue = |code: &str, detail: String, action: &str| {
                actions.insert(action.to_string());
                issues.push(json!({"code":code,"detail":detail,"action":action}));
            };
            let bound = process_id.as_ref().and_then(|id| live.iter().find(|p| &p.id == id));
            let running_bound = bound.filter(|p| matches!(p.state, ProcessState::Starting | ProcessState::Running));
            if let Some(id) = &process_id {
                match bound {
                    None => issue("stale_process_binding", format!("成员绑定进程 {id} 不在当前 Runtime 监管中"), "worker.repairStaleBindings"),
                    Some(p) if !matches!(p.state, ProcessState::Starting | ProcessState::Running) => issue(
                        "terminal_process_binding", format!("成员仍绑定已结束进程 {id}（{}）", p.state.as_str()), "worker.repairStaleBindings"),
                    Some(p) => {
                        if !process_alive(p.pid) {
                            issue("process_not_alive", format!("监管记录为 {:?} 但 pid {:?} 已不存在，等待监督者清理", p.state, p.pid), "worker.repairStaleBindings");
                        }
                    }
                }
            } else if status == "busy" {
                issue("busy_without_process", "成员为 busy 但没有受监管进程".into(), "检查租约并在到期后重试或 task.takeover");
            } else if state == "running" && template.as_deref() == Some("software-delivery")
                && matches!(role.as_str(), "implementer" | "tester") && status != "stopped"
            {
                issue("worker_not_running", format!("{} 成员没有运行中的本地 Worker", role), "swarm launch <swarmId>");
            }
            if let Some(at) = heartbeat {
                let age = now.saturating_sub(at);
                if age > 30_000 && status != "stopped" {
                    issue("heartbeat_stale", format!("成员心跳已 {} ms 未更新", age), "检查实际进程或 swarm launch");
                }
            } else if running_bound.is_some() {
                issue("heartbeat_missing", "进程在运行但成员没有心跳".into(), "检查 Worker 日志与进程状态");
            }
            let lease: Option<(String,String,i64)> = conn.query_row(
                "SELECT l.lease_id,l.task_id,l.expires_at_ms FROM task_leases l \
                 WHERE l.swarm_id=?1 AND l.member_id=?2 AND l.status='active' LIMIT 1",
                params![swarm_id, mid], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
            ).optional().map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
            if let Some((lease_id,task_id,expires)) = &lease {
                if *expires < now {
                    issue("lease_expired_active", format!("任务 {task_id} 的租约 {lease_id} 已过期仍标为 active"), "等待租约巡检；必要时 task.takeover");
                }
                if running_bound.is_none() {
                    issue("active_lease_without_process", format!("任务 {task_id} 持有租约 {lease_id} 但本机没有对应进程"), "等待租约到期或核对远程节点；必要时 task.takeover");
                }
            }
            members.push(json!({
                "memberId":mid, "name":name, "role":role, "status":status,
                "processId":process_id, "processState":bound.map(|p| p.state.as_str()),
                "pid":bound.and_then(|p| p.pid),
                "lastHeartbeatMs":heartbeat,
                "lastHeartbeatAgeMs":heartbeat.map(|at| now.saturating_sub(at)),
                "lease":lease.map(|(lease_id,task_id,expires)| json!({
                    "leaseId":lease_id,"taskId":task_id,"expiresAtMs":expires,
                    "expired":expires < now
                })),
                "issues":issues,
            }));
        }
        let healthy = members.iter().all(|m| m["issues"].as_array().is_some_and(Vec::is_empty));
        Ok(json!({
            "swarmId":swarm_id,"swarmState":state,"checkedAtMs":now,"healthy":healthy,
            "members":members,"actions":actions,
        }))
    }

    fn repair_stale_bindings(&mut self, params: &Value) -> Result<Value, RpcError> {
        let swarm_id = params["swarmId"].as_str().filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError::invalid_request("swarmId required"))?.to_string();
        let live = self.supervisor.as_ref().map(|s| s.list()).unwrap_or_default();
        let now = now_ms();
        let result = self.commit_write(Actor::runtime(), now, |tx| {
            let rows = {
                let mut stmt = tx.prepare(
                    "SELECT m.id,m.process_id,m.status FROM swarm_members m \
                     JOIN swarms s ON s.id=m.swarm_id WHERE m.swarm_id=?1",
                )?;
                let mapped = stmt.query_map(params![swarm_id], |r| Ok((
                    r.get::<_,String>(0)?, r.get::<_,Option<String>>(1)?, r.get::<_,String>(2)?,
                )))?.collect::<Result<Vec<_>,_>>()?;
                mapped
            };
            let mut repaired = Vec::new();
            let mut events = Vec::new();
            for (mid, pid, status) in rows {
                let Some(pid) = pid else { continue };
                let alive = live.iter().any(|p| p.id == pid && p.owner_kind == "swarm_member"
                    && p.owner_id == mid && matches!(p.state, ProcessState::Starting | ProcessState::Running));
                if alive { continue; }
                let active_lease: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM task_leases WHERE swarm_id=?1 AND member_id=?2 AND status='active'",
                    params![swarm_id, mid], |r| r.get(0),
                )?;
                let active_writer: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM task_writers WHERE swarm_id=?1 AND member_id=?2 AND ended_at_ms IS NULL",
                    params![swarm_id, mid], |r| r.get(0),
                )?;
                tx.execute(
                    "UPDATE swarm_members SET process_id=NULL, last_heartbeat_ms=NULL, updated_at_ms=?1 WHERE id=?2",
                    params![now, mid],
                )?;
                let mut actions = vec!["run worker.diagnose again"];
                if active_lease > 0 {
                    actions.push("wait for lease expiry or use task.takeover");
                } else if active_writer > 0 {
                    actions.push("verify and end stale writer via worker.writerEnd");
                } else if status == "busy" {
                    tx.execute("UPDATE swarm_members SET status='idle', updated_at_ms=?1 WHERE id=?2", params![now, mid])?;
                    actions.push("worker is idle; retry swarm launch if needed");
                }
                let event = NewEvent::new("member.stale_binding_repaired", json!({
                    "swarmId":swarm_id,"memberId":mid,"previousProcessId":pid,
                    "activeLease":active_lease>0,"activeWriter":active_writer>0,"actions":actions,
                }));
                events.push(event);
                repaired.push(json!({"memberId":mid,"previousProcessId":pid,"activeLease":active_lease>0,"activeWriter":active_writer>0,"actions":actions}));
            }
            Ok((repaired, events))
        });
        match result {
            Ok((repaired, records)) => {
                self.broadcast(&records);
                Ok(json!({"swarmId":swarm_id,"repaired":repaired,"count":repaired.len()}))
            }
            Err(message) => Err(RpcError::new(ErrorCode::Internal, message)),
        }
    }

    fn model_route(&mut self, params: &Value) -> Result<Value, RpcError> {
        let id = params["swarmId"].as_str().filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError::invalid_request("swarmId required"))?;
        let task_id = params["taskId"].as_str().filter(|s| !s.is_empty());
        if params["reload"] == true {
            let cfg = crate::config::SwarmConfig::load_from_home(&crate::paths::tango_home())
                .map_err(|e| RpcError::invalid_request(e.to_string()))?;
            let mut default = cfg.model_proxy.unwrap_or_default();
            let selection_key = task_id.unwrap_or(id);
            let route = if task_id.is_some() {
                std::mem::take(&mut default.task_routes).remove(selection_key)
            } else {
                std::mem::take(&mut default.routes).remove(selection_key)
            };
            // Add new explicit routes live, but never reset a running guard,
            // silently change prices, or remove a route into fallback.
            let current = self.model_routes.get(selection_key).map(|(p, _)| p);
            let unchanged_default = task_id.is_some() || current.is_some()
                || self.model_routes.get("").map(|(p, _)| p) == (!default.url.is_empty()).then_some(&default);
            if let (None, Some(new)) = (current, route.as_ref()) {
                if new.max_response_bytes >= self.max_frame_bytes {
                    return Err(RpcError::invalid_request("route exceeds running maxFrameBytes"));
                }
                let guard = new.upstream_guard().map_err(|e| RpcError::invalid_request(e.to_string()))?;
                self.model_routes.insert(selection_key.to_owned(), (new.clone(), Arc::new(guard)));
            } else if current != route.as_ref() || !unchanged_default {
                return Err(RpcError::new(ErrorCode::Conflict,
                    "active model route changed; restart after draining to apply changes"));
            }
        }
        let explicit_task = task_id.and_then(|tid| self.model_routes.get(tid).map(|r| (tid, r)));
        let explicit_swarm = self.model_routes.get(id).map(|r| (id, r));
        let selected = explicit_task.or(explicit_swarm);
        let (scope, p) = match selected {
            Some((key, (config, _))) => (
                if key.starts_with("t-") { "task" } else { "swarm" },
                config,
            ),
            None => ("default", self.model_routes.get("")
                .map(|r| &r.0)
                .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "no modelProxy route for swarm"))?),
        };
        let target = crate::broker::parse_http_url(&p.url).map_err(RpcError::invalid_request)?;
        Ok(json!({"swarmId":id, "taskId":task_id, "routeScope":scope, "explicit":scope != "default",
            "model":p.model, "host":target.host_header, "secretName":p.secret_name}))
    }

    fn start_model_request(
        &mut self,
        conn: &ConnectionHandle,
        request_id: &str,
        params: &Value,
    ) -> Result<(), RpcError> {
        let object = params
            .as_object()
            .ok_or_else(|| RpcError::invalid_request("params must be an object"))?;
        let req_str = |key: &str| -> Result<String, RpcError> {
            object
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    RpcError::invalid_request(format!("{key} must be a non-empty string"))
                })
        };
        let swarm_id = req_str("swarmId")?;
        let member_id = req_str("memberId")?;
        let task_id = req_str("taskId")?;
        let lease_id = req_str("leaseId")?;
        let fencing_token = object
            .get("fencingToken")
            .and_then(Value::as_i64)
            .ok_or_else(|| RpcError::invalid_request("fencingToken must be an integer"))?;
        let session_token = object
            .get("memberSessionToken")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                RpcError::new(
                    ErrorCode::Forbidden,
                    "memberSessionToken is required for model requests",
                )
            })?
            .to_string();
        let body = object
            .get("body")
            .cloned()
            .ok_or_else(|| RpcError::invalid_request("body is required"))?;
        let idempotency_key = match object.get("idempotencyKey") {
            None | Some(Value::Null) => None,
            Some(Value::String(key)) if !key.is_empty() => Some(key.clone()),
            Some(_) => {
                return Err(RpcError::invalid_request(
                    "idempotencyKey must be a non-empty string",
                ))
            }
        };
        let request = crate::model_proxy::RequestData::from_value(json!({
            "memberId": member_id,
            "swarmId": swarm_id,
            "taskId": task_id,
            "leaseId": lease_id,
            "fencingToken": fencing_token,
            "body": body,
        }))
        .map_err(|error| RpcError::invalid_request(format!("invalid model request: {error}")))?;
        let mut normalized_body = request
            .normalized_body()
            .map_err(|error| RpcError::invalid_request(format!("invalid model body: {error}")))?;
        // Operator-approved task route takes precedence over its Swarm route.
        // The caller supplies only taskId; it can never choose a model or host.
        let explicit_route = self.model_routes.get(&task_id)
            .or_else(|| self.model_routes.get(&swarm_id));
        let scoped_only = explicit_route.is_some();
        let Some((config, guard)) = explicit_route.or_else(|| self.model_routes.get("")).cloned() else {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                "model proxy is not configured",
            ));
        };
        let parsed = crate::broker::parse_http_url(&config.url)
            .map_err(|error| RpcError::new(ErrorCode::Internal, format!("model proxy: {error}")))?;

        // Capability check binds the caller to the assignment requirements.
        let caps_json: Option<String> = self
            .store()
            .connection()
            .query_row(
                "SELECT capabilities_json FROM swarm_members WHERE id=?1 AND swarm_id=?2 AND status != 'stopped'",
                params![member_id, swarm_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| RpcError::new(ErrorCode::Internal, format!("model member lookup: {e}")))?;
        let Some(caps_json) = caps_json else {
            return Err(RpcError::new(
                ErrorCode::Forbidden,
                "member is not active in this swarm",
            ));
        };
        let required_json: Option<String> = self
            .store()
            .connection()
            .query_row(
                "SELECT required_capabilities_json FROM tasks WHERE id=?1 AND swarm_id=?2",
                params![task_id, swarm_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| RpcError::new(ErrorCode::Internal, format!("model task lookup: {e}")))?;
        let Some(required_json) = required_json else {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                "task not found in swarm",
            ));
        };
        let caps: Vec<String> = serde_json::from_str(&caps_json).unwrap_or_default();
        let required: Vec<String> = serde_json::from_str(&required_json).unwrap_or_default();
        if !required
            .iter()
            .all(|needed| caps.iter().any(|cap| cap == needed || cap == "*"))
        {
            return Err(RpcError::new(
                ErrorCode::Forbidden,
                "member capabilities do not cover this task",
            ));
        }

        let secret_row: Option<(String, String, Option<String>, String, String, String)> = self
            .store()
            .connection()
            .query_row(
                "SELECT source,variable,swarm_id,allowed_hosts_json,inject_header,inject_format \
                 FROM secret_refs WHERE name=?1",
                params![config.secret_name],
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
            .map_err(|e| RpcError::new(ErrorCode::Internal, format!("model secret lookup: {e}")))?;
        if scoped_only && matches!(&secret_row, Some((_, _, None, ..))) {
            return Err(RpcError::new(ErrorCode::Conflict, "explicit model route requires a swarm-scoped secret"));
        }
        let Some((source, variable, scoped_swarm, hosts_json, inject_header, inject_format)) =
            secret_row
        else {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                "secret reference not found",
            ));
        };
        if let Some(scoped) = scoped_swarm {
            if scoped != swarm_id {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    "secret reference is scoped to a different swarm",
                ));
            }
        }
        let allowed_hosts: Vec<String> = serde_json::from_str(&hosts_json).unwrap_or_default();
        if allowed_hosts.is_empty() || !crate::broker::host_allowed(&allowed_hosts, &parsed) {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!(
                    "host {} is not allowed for secret {}",
                    parsed.host, config.secret_name
                ),
            ));
        }
        let env_file = crate::secrets::default_env_file();
        match crate::secrets::resolve_value(&source, &variable, &env_file) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    "secret value is not available",
                ))
            }
            Err(error) => {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    format!("secret value unavailable: {error}"),
                ))
            }
        }
        let direct_ids = crate::collab::direct::inject(
            self.store().connection(), &swarm_id, &member_id, &task_id,
            idempotency_key.as_deref(), &mut normalized_body,
        )?;
        let params_digest = crate::objects::sha256_hex(
            json!([
                "model.request",
                config.url,
                config.model,
                normalized_body,
                config.secret_name,
                source,
                variable,
                inject_header,
                inject_format,
                lease_id,
                fencing_token
            ])
            .to_string()
            .as_bytes(),
        );
        let begin_params = json!({
            "actor": member_id,
            "actionKind": "model.request",
            "risk": "idempotent_write",
            "swarmId": swarm_id,
            "taskId": task_id,
            "idempotencyKey": idempotency_key,
            "targetService": parsed.host_header,
            "paramsDigest": params_digest,
        });
        let now = now_ms();
        let policy = self.risk_policy.clone();
        let mut rpc_error: Option<RpcError> = None;
        let mut model_rejected = false;
        let reserve_plan = config.model_pricing().map(|pricing| {
            let serialized_len = serde_json::to_vec(&normalized_body)
                .map(|bytes| bytes.len())
                .unwrap_or(0);
            model_reserve_plan(pricing, &normalized_body, serialized_len)
        });
        let reservations_snapshot = self.model_reservations.clone();
        let mut reserve_out: Option<(f64, Vec<String>)> = None;
        let token_hash = crate::objects::sha256_hex(session_token.as_bytes());
        let tx_result = self.commit_write(Actor::runtime(), now, |tx| {
            let session: Option<(i64, String)> = tx
                .query_row(
                    "SELECT s.expires_at_ms,m.status FROM member_sessions s \
                     JOIN swarm_members m ON m.id=s.member_id AND m.swarm_id=s.swarm_id \
                     WHERE s.token_hash=?1 AND s.swarm_id=?2 AND s.member_id=?3 AND s.status='active'",
                    params![token_hash, swarm_id, member_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|error| StoreError::Invalid(format!("model session lookup: {error}")))?;
            let Some((expires_at_ms, member_status)) = session else {
                rpc_error = Some(RpcError::new(
                    ErrorCode::Forbidden,
                    "invalid or revoked member session token for this member/swarm",
                ));
                return Err(StoreError::Invalid("model session rejected".into()));
            };
            if expires_at_ms <= now || member_status == "stopped" {
                rpc_error = Some(RpcError::new(
                    ErrorCode::Forbidden,
                    "member session is expired or member stopped",
                ));
                return Err(StoreError::Invalid("model session rejected".into()));
            }
            let (begin_value, mut events) =
                match crate::collab::begin_action(tx, &begin_params, now, &policy) {
                    Ok(result) => result,
                    Err(error) => {
                        rpc_error = Some(error);
                        return Err(StoreError::Invalid("model action rejected".into()));
                    }
                };
            let action_id = begin_value
                .get("actionId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if begin_value.get("duplicate").and_then(Value::as_bool) == Some(true) {
                if begin_value.get("actionKind").and_then(Value::as_str) != Some("model.request") {
                    rpc_error = Some(RpcError::new(
                        ErrorCode::Conflict,
                        "idempotency key already belongs to a different action",
                    ));
                    return Err(StoreError::Invalid("model action rejected".into()));
                }
                let state = begin_value
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match state {
                    "denied" => {
                        let approval_id = begin_value
                            .get("approvalId")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let message = if approval_id.is_some() {
                            "model request approval was denied"
                        } else {
                            "model request denied by risk policy"
                        };
                        let mut details = json!({
                            "actionId": action_id,
                            "state": "denied",
                            "denied": true,
                        });
                        if let Some(approval_id) = approval_id {
                            details["approvalId"] = json!(approval_id);
                            details["approvalStatus"] = json!("denied");
                        }
                        rpc_error = Some(RpcError::with_details(
                            ErrorCode::Conflict,
                            message,
                            details,
                        ));
                        model_rejected = true;
                        return Ok((action_id, Vec::new()));
                    }
                    "intended" => {
                        if let Some(approval_id) = begin_value
                            .get("approvalId")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                        {
                            let approval_status = begin_value
                                .get("approvalStatus")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if approval_status != "approved" {
                                rpc_error = Some(RpcError::with_details(
                                    ErrorCode::Conflict,
                                    if approval_status == "denied" {
                                        "model request approval was denied"
                                    } else {
                                        "model request requires approval"
                                    },
                                    json!({
                                        "actionId": action_id,
                                        "state": "intended",
                                        "requiresApproval": approval_status != "denied",
                                        "approvalId": approval_id,
                                        "approvalStatus": approval_status,
                                    }),
                                ));
                                model_rejected = true;
                                return Ok((action_id, Vec::new()));
                            }
                        } else if begin_value.get("authorization").and_then(Value::as_str)
                            != Some("authorized")
                        {
                            rpc_error = Some(RpcError::new(
                                ErrorCode::Conflict,
                                "model request is not authorized",
                            ));
                            model_rejected = true;
                            return Ok((action_id, Vec::new()));
                        }
                        if let Err(error) = crate::collab::validate_broker_lease(
                            tx,
                            params,
                            &swarm_id,
                            &member_id,
                            Some(&task_id),
                            now,
                        ) {
                            rpc_error = Some(error);
                            return Err(StoreError::Invalid("model action rejected".into()));
                        }
                        if let Some(plan) = reserve_plan.as_ref() {
                            match check_model_budget(
                                tx,
                                &swarm_id,
                                &member_id,
                                &task_id,
                                plan,
                                &reservations_snapshot,
                            ) {
                                Ok(found) => reserve_out = Some(found),
                                Err(error) => {
                                    rpc_error = Some(error);
                                    return Err(StoreError::Invalid(
                                        "model action rejected".into(),
                                    ));
                                }
                            }
                        }
                        tx.execute(
                            "UPDATE action_ledger SET state='dispatched', updated_at_ms=?1 WHERE id=?2",
                            params![now, action_id],
                        )
                        .map_err(|error| {
                            StoreError::Invalid(format!("model action dispatch update: {error}"))
                        })?;
                        events.push(NewEvent::new(
                            "model.request_dispatched",
                            json!({
                                "actionId": action_id,
                                "swarmId": swarm_id,
                                "taskId": task_id,
                                "memberId": member_id,
                                "host": parsed.host_header,
                                "model": config.model,
                                "approved": true,
                            }),
                        ));
                        return Ok((action_id, events));
                    }
                    other => {
                        rpc_error = Some(RpcError::with_details(
                            ErrorCode::Conflict,
                            format!("model action already ended in state {other}"),
                            json!({ "actionId": action_id, "state": other, "duplicate": true }),
                        ));
                        model_rejected = true;
                        return Ok((action_id, Vec::new()));
                    }
                }
            }
            if begin_value.get("denied").and_then(Value::as_bool) == Some(true) {
                let rule = begin_value.get("policyRule").cloned().unwrap_or(Value::Null);
                rpc_error = Some(RpcError::with_details(
                    ErrorCode::Conflict,
                    "model request denied by risk policy",
                    json!({
                        "actionId": action_id,
                        "state": "denied",
                        "denied": true,
                        "policyRule": rule,
                    }),
                ));
                model_rejected = true;
                return Ok((action_id, events));
            }
            if begin_value.get("requiresApproval").and_then(Value::as_bool) == Some(true) {
                let approval_id = begin_value.get("approvalId").cloned().unwrap_or(Value::Null);
                let rule = begin_value.get("policyRule").cloned().unwrap_or(Value::Null);
                rpc_error = Some(RpcError::with_details(
                    ErrorCode::Conflict,
                    "model request requires approval",
                    json!({
                        "actionId": action_id,
                        "state": "intended",
                        "requiresApproval": true,
                        "approvalId": approval_id,
                        "policyRule": rule,
                    }),
                ));
                if !direct_ids.is_empty() {
                    tx.execute(
                        "UPDATE action_ledger SET result_json=?1 WHERE id=?2",
                        params![json!({"directIds":direct_ids}).to_string(), action_id],
                    )?;
                }
                model_rejected = true;
                return Ok((action_id, events));
            }
            if let Err(error) = crate::collab::validate_broker_lease(
                tx,
                params,
                &swarm_id,
                &member_id,
                Some(&task_id),
                now,
            ) {
                rpc_error = Some(error);
                return Err(StoreError::Invalid("model action rejected".into()));
            }
            if let Some(plan) = reserve_plan.as_ref() {
                match check_model_budget(
                    tx,
                    &swarm_id,
                    &member_id,
                    &task_id,
                    plan,
                    &reservations_snapshot,
                ) {
                    Ok(found) => reserve_out = Some(found),
                    Err(error) => {
                        rpc_error = Some(error);
                        return Err(StoreError::Invalid("model action rejected".into()));
                    }
                }
            }
            tx.execute(
                "UPDATE action_ledger SET state='dispatched', updated_at_ms=?1 WHERE id=?2",
                params![now, action_id],
            )
            .map_err(|error| {
                StoreError::Invalid(format!("model action dispatch update: {error}"))
            })?;
            events.push(NewEvent::new(
                "model.request_dispatched",
                json!({
                    "actionId": action_id,
                    "swarmId": swarm_id,
                    "taskId": task_id,
                    "memberId": member_id,
                    "host": parsed.host_header,
                    "model": config.model,
                }),
            ));
            Ok((action_id, events))
        });
        let action_id = match tx_result {
            Ok((action_id, _records)) => {
                if model_rejected {
                    return Err(rpc_error.unwrap_or_else(|| {
                        RpcError::new(ErrorCode::Conflict, "model request was not authorized")
                    }));
                }
                action_id
            }
            Err(error) => {
                if let Some(rpc_error) = rpc_error {
                    return Err(rpc_error);
                }
                return Err(RpcError::new(
                    ErrorCode::Internal,
                    format!("model action transaction failed: {error}"),
                ));
            }
        };

        self.next_job_id = self.next_job_id.wrapping_add(1);
        let job_id = self.next_job_id;
        if let Some((amount_cny, swarm_ids)) = reserve_out {
            self.model_reservations.push(ModelReservation {
                job_id,
                swarm_ids,
                task_id: task_id.clone(),
                member_id: member_id.clone(),
                amount_cny,
            });
        }
        self.pending_jobs.insert(
            job_id,
            PendingJob {
                conn_id: Some(conn.id()),
                conn: Some(conn.clone()),
                request_id: Some(request_id.to_string()),
                cancel: None,
                backup: false,
                mutating: true,
            },
        );
        let tx = self.engine_tx.clone();
        let meta = ModelJobMeta {
            direct_ids,
            lease_id,
            fencing_token,
            pricing: config.model_pricing(),
            action_id: action_id.clone(),
            swarm_id,
            task_id,
            member_id,
            host: parsed.host_header,
            model: config.model.clone(),
        };
        let spawn_result = std::thread::Builder::new()
            .name(format!("swarm-model-{job_id}"))
            .spawn(move || {
                let result = (|| -> Result<ModelReply, RpcError> {
                    let value = crate::secrets::resolve_value(&source, &variable, &env_file)
                        .map_err(|_| {
                            RpcError::new(ErrorCode::Conflict, "model secret unavailable")
                        })?
                        .ok_or_else(|| {
                            RpcError::new(ErrorCode::Conflict, "model secret unavailable")
                        })?;
                    let mut upstream_body = normalized_body;
                    if let Some(map) = upstream_body.as_object_mut() {
                        map.insert("model".into(), json!(config.model));
                    }
                    let mut upstream_request = request;
                    upstream_request.body = upstream_body;
                    upstream_request.validate_structure().map_err(|_| {
                        RpcError::new(ErrorCode::InvalidRequest, "invalid model request")
                    })?;
                    let target = crate::model_proxy::ProviderTarget::new(config.url)
                        .map_err(|_| {
                            RpcError::new(ErrorCode::Conflict, "invalid model proxy target")
                        })?
                        .with_guard(Arc::clone(&guard))
                        .with_timeouts(
                            Duration::from_millis(config.connect_timeout_ms),
                            Duration::from_millis(config.read_timeout_ms),
                            Duration::from_millis(config.write_timeout_ms),
                        )
                        .with_max_response_bytes(config.max_response_bytes);
                    let header_value = inject_format.replace("{value}", &value);
                    let target = target
                        .with_header(inject_header, header_value)
                        .map_err(|_| {
                            RpcError::new(ErrorCode::Conflict, "invalid model credential header")
                        })?;
                    let expected_member = upstream_request.member_id.clone();
                    let expected_task = upstream_request.task_id.clone();
                    let expected_lease = upstream_request.lease_id.clone();
                    let reply_result =
                        crate::model_proxy::proxy_sse(&upstream_request, &target, |seen| {
                            if seen.member_id == expected_member
                                && seen.task_id == expected_task
                                && seen.lease_id == expected_lease
                            {
                                Ok(())
                            } else {
                                Err(crate::model_proxy::ProxyError::unauthorized(
                                    "model identity mismatch",
                                ))
                            }
                        });
                    let reply = reply_result.map_err(|error| {
                        let code = match error.kind {
                            crate::model_proxy::ProxyErrorKind::InvalidRequest => {
                                ErrorCode::InvalidRequest
                            }
                            crate::model_proxy::ProxyErrorKind::Unauthorized => {
                                ErrorCode::Forbidden
                            }
                            crate::model_proxy::ProxyErrorKind::Cancelled => ErrorCode::Cancelled,
                            _ => ErrorCode::Conflict,
                        };
                        RpcError::new(code, format!("model proxy failed: {}", error.kind))
                    })?;
                    let body_bytes = reply.body.len();
                    Ok(ModelReply {
                        status: reply.status,
                        content_type: reply.content_type,
                        body: String::from_utf8_lossy(&reply.body).into_owned(),
                        body_bytes,
                    })
                })();
                let outcome = JobOutcome::ModelResponse { meta, result };
                let _ = tx.send(EngineMsg::CompleteJob { job_id, outcome });
            });
        if let Err(error) = spawn_result {
            self.pending_jobs.remove(&job_id);
            self.model_reservations.retain(|r| r.job_id != job_id);
            let message = format!("failed to start model worker: {error}");
            let action_for_fail = action_id;
            let now = now_ms();
            let _ = self.commit_write(Actor::runtime(), now, move |tx| {
                tx.execute(
                    "UPDATE action_ledger SET state='failed', result_json=?1, updated_at_ms=?2 WHERE id=?3",
                    params![json!({ "errorCode": "Internal" }).to_string(), now, action_for_fail],
                )?;
                Ok(((), Vec::new()))
            });
            return Err(RpcError::new(ErrorCode::Internal, message));
        }
        Ok(())
    }

    fn run_delivery_write(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        let now = now_ms();
        let root = self.root.clone();
        let mut rpc_error: Option<RpcError> = None;
        let result = self
            .store_mut()
            .write_tx_with_events(Actor::runtime(), now, |tx| {
                match crate::delivery::handle(tx, &root, method, params, now) {
                    Ok((value, events)) => Ok((value, events)),
                    Err(error) => {
                        rpc_error = Some(error);
                        Err(StoreError::Invalid("delivery rejected".into()))
                    }
                }
            });
        match result {
            Ok((value, records)) => {
                self.broadcast(&records);
                Ok(value)
            }
            Err(StoreError::Invalid(message))
                if message == "delivery rejected" && rpc_error.is_some() =>
            {
                Err(rpc_error
                    .unwrap_or_else(|| RpcError::new(ErrorCode::Internal, "delivery rejected")))
            }
            Err(error) => Err(RpcError::new(
                ErrorCode::Internal,
                format!("delivery failed: {error}"),
            )),
        }
    }

    fn status(&self) -> Result<Value, RpcError> {
        let store = self.store();
        let last_event_seq = store
            .last_event_seq()
            .map_err(|e| RpcError::new(ErrorCode::Internal, format!("status query failed: {e}")))?;
        let (objects, bytes): (i64, i64) = store
            .connection()
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM objects",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|e| RpcError::new(ErrorCode::Internal, format!("status query failed: {e}")))?;
        let active_processes: i64 = if let Some(supervisor) = &self.supervisor {
            supervisor.active_count() as i64
        } else {
            store
                .connection()
                .query_row(
                    "SELECT COUNT(*) FROM supervised_processes WHERE state IN ('starting','running')",
                    [],
                    |row| row.get(0),
                )
                .unwrap_or(0)
        };
        let last_backup = self
            .shared
            .last_backup
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .map(|b| json!({ "id": b.id, "atMs": b.at_ms, "ok": b.ok }));
        let uptime_ms = self
            .shared
            .started_instant
            .elapsed()
            .as_millis()
            .min(u64::MAX as u128) as u64;
        Ok(json!({
            "state": if self.shared.is_draining() { "draining" } else { "running" },
            "runtimeId": self.shared.runtime_id,
            "pid": self.shared.pid,
            "runtimeVersion": self.shared.runtime_version,
            "executable": self.shared.executable,
            "binarySha256": self.shared.binary_sha256,
            "executableModifiedAtMs": self.shared.executable_modified_at_ms,
            "protocolVersion": self.shared.protocol_version,
            "schemaVersion": self.shared.schema_version,
            "startedAtMs": self.shared.started_at_ms,
            "uptimeMs": uptime_ms,
            "lastEventSeq": last_event_seq,
            "activeSubscriptions": self.shared.active_subscriptions.load(Ordering::SeqCst),
            "activeProcesses": active_processes,
            "lastBackup": last_backup,
            "disk": { "objects": objects, "bytes": bytes }
        }))
    }

    /// Single write helper: commits the transaction's events and broadcasts
    /// each committed record after the commit succeeds. On failure nothing is
    /// broadcast and no sequence number is consumed.
    fn commit_write<T>(
        &mut self,
        actor: Actor,
        now_ms: i64,
        f: impl FnOnce(&Transaction<'_>) -> Result<(T, Vec<NewEvent>), StoreError>,
    ) -> Result<(T, Vec<EventRecord>), String> {
        let (value, records) = self
            .store_mut()
            .write_tx_with_events(actor, now_ms, f)
            .map_err(|e| format!("failed to append event: {e}"))?;
        self.broadcast(&records);
        Ok((value, records))
    }

    fn broadcast(&mut self, records: &[EventRecord]) {
        for record in records {
            let targets: Vec<String> = self
                .subscriptions
                .iter()
                .filter(|(_, entry)| kind_matches(&record.kind, &entry.filters))
                .map(|(id, _)| id.clone())
                .collect();
            for subscription_id in targets {
                let frame = EventFrame {
                    subscription_id: subscription_id.clone(),
                    seq: record.seq,
                    event_id: record.event_id.clone(),
                    occurred_at_ms: record.occurred_at_ms,
                    kind: record.kind.clone(),
                    payload: record.payload.clone(),
                };
                let outcome = match self.subscriptions.get(&subscription_id) {
                    Some(entry) => entry.handle.push(frame),
                    None => continue,
                };
                if outcome == PushOutcome::Lag {
                    if self.subscriptions.remove(&subscription_id).is_some() {
                        decrement_by(&self.shared.active_subscriptions, 1);
                    }
                }
            }
        }
    }

    fn remove_connection_subscriptions(&mut self, conn_id: u64) {
        let ids: Vec<String> = self
            .subscriptions
            .iter()
            .filter(|(_, entry)| entry.conn_id == conn_id)
            .map(|(id, _)| id.clone())
            .collect();
        let mut removed = 0usize;
        for id in ids {
            if let Some(entry) = self.subscriptions.remove(&id) {
                entry.handle.stop();
                removed += 1;
            }
        }
        decrement_by(&self.shared.active_subscriptions, removed);
    }

    fn close_all_subscriptions(&mut self, reason: &str) -> usize {
        let entries: Vec<SubscriptionEntry> = self.subscriptions.drain().map(|(_, e)| e).collect();
        let count = entries.len();
        for entry in entries {
            entry.handle.begin_shutdown_close(reason);
        }
        decrement_by(&self.shared.active_subscriptions, count);
        count
    }

    fn commit_event(&mut self, actor: Actor, event: NewEvent, now_ms: i64) -> Result<u64, String> {
        let (_, records) = self.commit_write(actor, now_ms, move |_tx| Ok(((), vec![event])))?;
        records
            .first()
            .map(|record| record.seq)
            .ok_or_else(|| "event was not committed".to_string())
    }

    fn shutdown(&mut self) -> Result<(), String> {
        let entries: Vec<SubscriptionEntry> = self.subscriptions.drain().map(|(_, e)| e).collect();
        let count = entries.len();
        for entry in entries {
            entry.handle.stop();
        }
        decrement_by(&self.shared.active_subscriptions, count);
        if let Some(store) = self.store.take() {
            let checkpoint =
                store
                    .connection()
                    .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    });
            match checkpoint {
                Ok((busy, log, checkpointed)) => {
                    if busy != 0 {
                        self.log.warn(
                            "runtime.wal_checkpoint_busy",
                            json!({ "busy": busy, "log": log, "checkpointed": checkpointed }),
                        );
                    }
                }
                Err(e) => {
                    self.log.warn(
                        "runtime.wal_checkpoint_failed",
                        json!({ "error": e.to_string() }),
                    );
                }
            }
            drop(store);
        }
        Ok(())
    }
}

fn decrement_by(counter: &AtomicUsize, amount: usize) {
    if amount == 0 {
        return;
    }
    let mut current = counter.load(Ordering::SeqCst);
    loop {
        let next = current.saturating_sub(amount);
        match counter.compare_exchange_weak(current, next, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return,
            Err(actual) => current = actual,
        }
    }
}

fn parse_subscribe_params(params: &Value) -> Result<(Option<u64>, Option<Vec<String>>), RpcError> {
    let object = params
        .as_object()
        .ok_or_else(|| RpcError::invalid_request("params must be an object"))?;
    let after_seq =
        match object.get("afterSeq") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_u64().ok_or_else(|| {
                RpcError::invalid_request("afterSeq must be a non-negative integer")
            })?),
        };
    let kinds = match object.get("kinds") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => {
            let mut filters = Vec::with_capacity(items.len());
            for item in items {
                let kind = item.as_str().ok_or_else(|| {
                    RpcError::invalid_request("kinds must be an array of non-empty strings")
                })?;
                if kind.is_empty() {
                    return Err(RpcError::invalid_request(
                        "kinds must be an array of non-empty strings",
                    ));
                }
                filters.push(kind.to_string());
            }
            Some(filters)
        }
        Some(_) => {
            return Err(RpcError::invalid_request(
                "kinds must be an array of non-empty strings",
            ))
        }
    };
    Ok((after_seq, kinds))
}

/// Builds the `hello_ack` frame from Engine handshake facts.
pub fn build_hello_ack(info: HandshakeInfo) -> HelloAck {
    HelloAck {
        protocol_version: PROTOCOL_VERSION,
        runtime_id: info.runtime_id,
        runtime_version: info.runtime_version,
        schema_version: info.schema_version,
        last_event_seq: info.last_event_seq,
        pid: info.pid,
        capabilities: CAPABILITIES.iter().map(|s| s.to_string()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_matches_exact_prefix_and_empty() {
        assert!(kind_matches("task.created", &[]));
        assert!(kind_matches("task.created", &["task.".into()]));
        assert!(kind_matches("task.created", &["task.created".into()]));
        assert!(!kind_matches("task.created", &["object.".into()]));
        assert!(!kind_matches(
            "task.created",
            &["task.created.extra".into()]
        ));
        assert!(kind_matches(
            "object.put",
            &["task.".into(), "object.put".into()]
        ));
    }

    #[test]
    fn subscribe_params_validate_types() {
        let ok = parse_subscribe_params(&json!({"afterSeq": 4, "kinds": ["task.", "x"]}))
            .expect("valid params");
        assert_eq!(ok.0, Some(4));
        assert_eq!(ok.1, Some(vec!["task.".to_string(), "x".to_string()]));
        let empty = parse_subscribe_params(&json!({"kinds": []})).unwrap();
        assert_eq!(empty, (None, Some(Vec::new())));
        let omitted = parse_subscribe_params(&json!({})).unwrap();
        assert_eq!(omitted, (None, None));

        for bad in [
            json!(null),
            json!([]),
            json!({"afterSeq": -1}),
            json!({"afterSeq": "1"}),
            json!({"afterSeq": 1.5}),
            json!({"kinds": "task."}),
            json!({"kinds": [""]}),
            json!({"kinds": [1]}),
        ] {
            let error = parse_subscribe_params(&bad).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidRequest, "params: {bad}");
        }
    }

    #[test]
    fn kind_prefix_filter_is_case_sensitive() {
        assert!(!kind_matches("Task.created", &["task.".into()]));
    }
}
