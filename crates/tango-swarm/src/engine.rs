//! Single-writer engine thread.
//!
//! The Engine owns the only writable SQLite connection. Connections talk to it
//! through [`EngineMsg`] over a channel; every mutating operation and every
//! request that needs committed data is routed through this thread.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::events::{Actor, NewEvent};
use crate::lifecycle::{RuntimeLog, ShutdownSignal, MAX_SHUTDOWN_GRACE_MS};
use crate::protocol::{ErrorCode, HelloAck, Response, RpcError, PROTOCOL_VERSION};
use crate::server::ConnectionHandle;
use crate::store::Store;

pub const CAPABILITIES: &[&str] = &["events", "backup", "upgrade"];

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
        Self {
            runtime_id,
            runtime_version,
            schema_version,
            protocol_version: PROTOCOL_VERSION,
            started_at_ms,
            started_instant,
            pid,
            draining: AtomicBool::new(false),
            active_requests: AtomicUsize::new(0),
            active_mutations: AtomicUsize::new(0),
            active_subscriptions: AtomicUsize::new(0),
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
        let prev = self
            .active_requests
            .fetch_sub(1, Ordering::SeqCst);
        debug_assert!(prev > 0, "request_finished called without matching start");
        let _guard = self.drain_lock.lock().unwrap_or_else(|p| p.into_inner());
        self.drain_cv.notify_all();
    }

    pub fn mutation_started(&self) {
        self.active_mutations.fetch_add(1, Ordering::SeqCst);
    }

    pub fn mutation_finished(&self) {
        let prev = self
            .active_mutations
            .fetch_sub(1, Ordering::SeqCst);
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
        self.tx.send(msg).map_err(|_| "engine is not running".to_string())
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
        let handle = self
            .join
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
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
        "runtime.shutdown" | "runtime.prepareUpgrade" | "backup.create"
    )
}

pub struct Engine;

impl Engine {
    pub fn start(
        store: Store,
        shared: Arc<SharedState>,
        signal: Arc<ShutdownSignal>,
        log: RuntimeLog,
        default_shutdown_grace_ms: u64,
    ) -> Result<EngineHandle, crate::lifecycle::ServerError> {
        let (tx, rx) = mpsc::channel::<EngineMsg>();
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let handle_shared = shared.clone();
        let join = std::thread::Builder::new()
            .name("swarm-engine".into())
            .spawn(move || {
                let mut core = EngineCore {
                    store: Some(store),
                    shared,
                    signal,
                    log,
                    default_shutdown_grace_ms,
                    cancelled: HashSet::new(),
                    active: HashSet::new(),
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
    Shutdown {
        response: Response,
        grace_ms: Option<u64>,
    },
}

struct EngineCore {
    store: Option<Store>,
    shared: Arc<SharedState>,
    signal: Arc<ShutdownSignal>,
    log: RuntimeLog,
    default_shutdown_grace_ms: u64,
    cancelled: HashSet<(u64, String)>,
    active: HashSet<(u64, String)>,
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
                        self.cancelled.insert((conn_id, id));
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
        let last_event_seq = self
            .store()
            .last_event_seq()
            .map_err(|e| RpcError::new(ErrorCode::Internal, format!("event sequence unavailable: {e}")))?;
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
            self.dispatch(&id, &method, &params)
        };
        self.active.remove(&key);

        match handled {
            Handled::Response(response) => {
                let _ = conn.respond_by_id(&id, response);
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

    fn dispatch(&mut self, id: &str, method: &str, params: &Value) -> Handled {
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
                                RpcError::invalid_request(
                                    "graceMs must be a non-negative integer",
                                ),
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
            _ => Handled::Response(Response::err(
                id,
                RpcError::new(ErrorCode::NotFound, format!("method not found: {method}")),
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
        let active_processes: i64 = store
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM supervised_processes WHERE state IN ('starting','running')",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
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

    fn commit_event(&mut self, actor: Actor, event: NewEvent, now_ms: i64) -> Result<u64, String> {
        let actor_for_insert = actor.clone();
        self.store_mut()
            .write_tx(actor, now_ms, move |tx| {
                let seq = crate::events::insert_event(tx, &actor_for_insert, now_ms, &event)?;
                Ok((seq, Vec::new()))
            })
            .map_err(|e| format!("failed to append event: {e}"))
    }

    fn shutdown(&mut self) -> Result<(), String> {
        if let Some(store) = self.store.take() {
            let checkpoint = store.connection().query_row(
                "PRAGMA wal_checkpoint(TRUNCATE)",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            );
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
                    self.log
                        .warn("runtime.wal_checkpoint_failed", json!({ "error": e.to_string() }));
                }
            }
            drop(store);
        }
        Ok(())
    }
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
