//! Cross-platform process supervision and orphan recovery.
//!
//! Each supervised process is launched in its own tree-isolation unit (a Unix
//! session/process group via `setsid`, or a Windows Job Object with
//! `KILL_ON_JOB_CLOSE`). A monitor thread reaps the child, records its exit
//! state through the [`ProcessJournal`], and wakes waiters. Stop operations
//! signal the whole tree first and force-kill when the grace period expires.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;
#[cfg(not(any(unix, windows)))]
mod unsupported;
#[cfg(not(any(unix, windows)))]
use unsupported as platform;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rusqlite::params;
use serde_json::json;

use crate::events::{Actor, NewEvent};
use crate::paths::restrict_root_permissions;
use crate::store::{Store, StoreError};
use crate::util::{now_ms, uuid_v4};

#[derive(Debug)]
pub enum SupervisorError {
    Invalid(String),
    Io(String),
    Spawn(String),
    Journal(String),
    NotFound(String),
    Timeout(String),
}

impl std::fmt::Display for SupervisorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SupervisorError::Invalid(m) => write!(f, "invalid process spec: {m}"),
            SupervisorError::Io(m) => write!(f, "supervisor i/o error: {m}"),
            SupervisorError::Spawn(m) => write!(f, "failed to spawn process: {m}"),
            SupervisorError::Journal(m) => write!(f, "process journal error: {m}"),
            SupervisorError::NotFound(m) => write!(f, "process not found: {m}"),
            SupervisorError::Timeout(m) => write!(f, "process operation timed out: {m}"),
        }
    }
}

impl std::error::Error for SupervisorError {}

impl From<std::io::Error> for SupervisorError {
    fn from(error: std::io::Error) -> Self {
        SupervisorError::Io(error.to_string())
    }
}

/// Description of a process to launch. `env` values are passed only in memory
/// and are never persisted.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    #[serde(skip)]
    pub env: Vec<(String, String)>,
    pub log_dir: PathBuf,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedSpec<'a> {
    program: &'a Path,
    args: &'a [String],
    cwd: &'a Path,
    log_dir: &'a Path,
    env_keys: Vec<&'a str>,
}

impl ProcessSpec {
    /// Persisted representation: logical command description plus environment
    /// variable names, never environment values.
    pub fn persisted_json(&self) -> String {
        let persisted = PersistedSpec {
            program: &self.program,
            args: &self.args,
            cwd: &self.cwd,
            log_dir: &self.log_dir,
            env_keys: self.env.iter().map(|(k, _)| k.as_str()).collect(),
        };
        serde_json::to_string(&persisted).unwrap_or_else(|_| "{}".to_string())
    }

    fn validate(&self) -> Result<(), SupervisorError> {
        if self.program.as_os_str().is_empty() {
            return Err(SupervisorError::Invalid(
                "program must not be empty".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExitInfo {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub success: bool,
}

impl ExitInfo {
    pub fn failed() -> Self {
        Self {
            code: None,
            signal: None,
            success: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProcessState {
    Starting,
    Running,
    Exited,
    Stopped,
    Failed,
    Unknown,
}

impl ProcessState {
    pub fn as_str(self) -> &'static str {
        match self {
            ProcessState::Starting => "starting",
            ProcessState::Running => "running",
            ProcessState::Exited => "exited",
            ProcessState::Stopped => "stopped",
            ProcessState::Failed => "failed",
            ProcessState::Unknown => "unknown",
        }
    }

    fn from_db(value: &str) -> Option<Self> {
        match value {
            "starting" => Some(ProcessState::Starting),
            "running" => Some(ProcessState::Running),
            "exited" => Some(ProcessState::Exited),
            "stopped" => Some(ProcessState::Stopped),
            "failed" => Some(ProcessState::Failed),
            "unknown" => Some(ProcessState::Unknown),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            ProcessState::Exited | ProcessState::Stopped | ProcessState::Failed | ProcessState::Unknown
        )
    }
}

impl std::fmt::Display for ProcessState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone)]
pub struct ProcessRecord {
    pub id: String,
    pub owner_kind: String,
    pub owner_id: String,
    pub pid: Option<u32>,
    pub boot_key: Option<String>,
    pub spec_json: String,
    pub state: ProcessState,
    pub started_at_ms: i64,
    pub ended_at_ms: Option<i64>,
    pub exit: Option<ExitInfo>,
}

/// Durable sink for process lifecycle transitions. The runtime uses an
/// Engine-backed journal; tests use an in-memory one.
pub trait ProcessJournal: Send + Sync {
    fn starting(&self, record: &ProcessRecord) -> Result<(), String>;
    fn running(&self, id: &str, pid: u32, boot_key: Option<&str>) -> Result<(), String>;
    fn finished(
        &self,
        id: &str,
        state: ProcessState,
        exit: &ExitInfo,
        ended_at_ms: i64,
    ) -> Result<(), String>;
    fn orphaned(&self, record: &ProcessRecord) -> Result<(), String>;
}

#[derive(Debug, Clone)]
pub struct SpawnedProcess {
    pub id: String,
    pub pid: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    Exited,
    Signaled,
    Killed,
}

struct EntryState {
    pid: Option<u32>,
    boot_key: Option<String>,
    state: ProcessState,
    exit: Option<ExitInfo>,
    ended_at_ms: Option<i64>,
}

struct Entry {
    id: String,
    owner_kind: String,
    owner_id: String,
    spec_json: String,
    started_at_ms: i64,
    stop_requested: AtomicBool,
    state: Mutex<EntryState>,
    cv: Condvar,
    tree: platform::TreeHandle,
}

impl Entry {
    fn lock(&self) -> std::sync::MutexGuard<'_, EntryState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn record(&self, state: &EntryState) -> ProcessRecord {
        ProcessRecord {
            id: self.id.clone(),
            owner_kind: self.owner_kind.clone(),
            owner_id: self.owner_id.clone(),
            pid: state.pid,
            boot_key: state.boot_key.clone(),
            spec_json: self.spec_json.clone(),
            state: state.state,
            started_at_ms: self.started_at_ms,
            ended_at_ms: state.ended_at_ms,
            exit: state.exit.clone(),
        }
    }
}

pub struct Supervisor {
    journal: Arc<dyn ProcessJournal>,
    entries: Mutex<HashMap<String, Arc<Entry>>>,
    active: Arc<AtomicUsize>,
}

impl Supervisor {
    pub fn new<J: ProcessJournal + 'static>(journal: Arc<J>) -> Result<Self, SupervisorError> {
        Ok(Self {
            journal: journal as Arc<dyn ProcessJournal>,
            entries: Mutex::new(HashMap::new()),
            active: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub fn active_count(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    pub fn spawn(
        &self,
        owner_kind: &str,
        owner_id: &str,
        spec: ProcessSpec,
    ) -> Result<SpawnedProcess, SupervisorError> {
        spec.validate()?;
        std::fs::create_dir_all(&spec.log_dir)?;
        let _ = restrict_root_permissions(&spec.log_dir);
        let id = format!("p-{}", uuid_v4());
        let started_at_ms = now_ms();
        let spec_json = spec.persisted_json();
        let starting_record = ProcessRecord {
            id: id.clone(),
            owner_kind: owner_kind.to_string(),
            owner_id: owner_id.to_string(),
            pid: None,
            boot_key: None,
            spec_json: spec_json.clone(),
            state: ProcessState::Starting,
            started_at_ms,
            ended_at_ms: None,
            exit: None,
        };
        self.journal
            .starting(&starting_record)
            .map_err(SupervisorError::Journal)?;

        let (child, tree, pid, boot_key) = match platform::spawn(&spec, &id) {
            Ok(spawned) => spawned,
            Err(error) => {
                let exit = ExitInfo::failed();
                let _ = self.journal.finished(
                    &id,
                    ProcessState::Failed,
                    &exit,
                    now_ms(),
                );
                return Err(error);
            }
        };

        if let Err(error) = self.journal.running(&id, pid, boot_key.as_deref()) {
            let _ = tree.terminate(true);
            let exit = ExitInfo::failed();
            let _ = self
                .journal
                .finished(&id, ProcessState::Failed, &exit, now_ms());
            return Err(SupervisorError::Journal(error));
        }

        let entry = Arc::new(Entry {
            id: id.clone(),
            owner_kind: owner_kind.to_string(),
            owner_id: owner_id.to_string(),
            spec_json,
            started_at_ms,
            stop_requested: AtomicBool::new(false),
            state: Mutex::new(EntryState {
                pid: Some(pid),
                boot_key: boot_key.clone(),
                state: ProcessState::Running,
                exit: None,
                ended_at_ms: None,
            }),
            cv: Condvar::new(),
            tree,
        });
        {
            let mut map = self.entries.lock().unwrap_or_else(|p| p.into_inner());
            map.insert(id.clone(), entry.clone());
        }
        self.active.fetch_add(1, Ordering::SeqCst);

        let journal = self.journal.clone();
        let monitor_entry = entry.clone();
        let active_counter = self.active.clone();
        let thread_name = format!("swarm-proc-{id}");
        let spawned = std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || monitor_process(monitor_entry, journal, child, active_counter));
        if let Err(error) = spawned {
            // Could not start the monitor: terminate the child and record failure.
            let _ = entry.tree.terminate(true);
            let exit = ExitInfo::failed();
            let ended_at_ms = now_ms();
            let changed = {
                let mut locked = entry.lock();
                if locked.state.is_terminal() {
                    false
                } else {
                    let _ = self
                        .journal
                        .finished(&id, ProcessState::Failed, &exit, ended_at_ms);
                    locked.state = ProcessState::Failed;
                    locked.exit = Some(exit);
                    locked.ended_at_ms = Some(ended_at_ms);
                    true
                }
            };
            if changed {
                self.active.fetch_sub(1, Ordering::SeqCst);
            }
            entry.cv.notify_all();
            return Err(SupervisorError::Spawn(format!(
                "failed to spawn monitor thread: {error}"
            )));
        }

        Ok(SpawnedProcess { id, pid })
    }

    pub fn wait(
        &self,
        id: &str,
        timeout: Duration,
    ) -> Result<Option<ExitInfo>, SupervisorError> {
        let entry = self.get_entry(id)?;
        let deadline = Instant::now() + timeout;
        let mut state = entry.lock();
        loop {
            if state.state.is_terminal() {
                return Ok(state.exit.clone());
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let (next, _) = entry
                .cv
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .unwrap_or_else(|p| p.into_inner());
            state = next;
        }
    }

    pub fn stop(
        &self,
        id: &str,
        grace: Duration,
    ) -> Result<StopOutcome, SupervisorError> {
        let entry = self.get_entry(id)?;
        {
            let state = entry.lock();
            if state.state.is_terminal() {
                return Ok(if state.state == ProcessState::Stopped {
                    StopOutcome::Signaled
                } else {
                    StopOutcome::Exited
                });
            }
        }
        entry.stop_requested.store(true, Ordering::SeqCst);
        entry.tree.terminate(false)?;
        let deadline = Instant::now() + grace;
        {
            let mut state = entry.lock();
            loop {
                if state.state.is_terminal() {
                    return Ok(if state.state == ProcessState::Stopped {
                        StopOutcome::Signaled
                    } else {
                        StopOutcome::Exited
                    });
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (next, _) = entry
                    .cv
                    .wait_timeout(state, deadline.saturating_duration_since(now))
                    .unwrap_or_else(|p| p.into_inner());
                state = next;
            }
        }
        entry.tree.terminate(true)?;
        let kill_deadline = Instant::now() + Duration::from_secs(5);
        let mut state = entry.lock();
        loop {
            if state.state.is_terminal() {
                return Ok(StopOutcome::Killed);
            }
            let now = Instant::now();
            if now >= kill_deadline {
                return Err(SupervisorError::Timeout(format!(
                    "process {id} did not exit after force kill"
                )));
            }
            let (next, _) = entry
                .cv
                .wait_timeout(state, kill_deadline.saturating_duration_since(now))
                .unwrap_or_else(|p| p.into_inner());
            state = next;
        }
    }

    /// Signals all active processes, waits up to `grace` for them to exit, then
    /// force-kills any survivors. Used during runtime shutdown.
    pub fn stop_all(&self, grace: Duration) -> Result<(), SupervisorError> {
        let active: Vec<Arc<Entry>> = {
            let map = self.entries.lock().unwrap_or_else(|p| p.into_inner());
            map.values()
                .filter(|entry| !entry.lock().state.is_terminal())
                .cloned()
                .collect()
        };
        if active.is_empty() {
            return Ok(());
        }
        for entry in &active {
            entry.stop_requested.store(true, Ordering::SeqCst);
            let _ = entry.tree.terminate(false);
        }
        let deadline = Instant::now() + grace;
        for entry in &active {
            let mut state = entry.lock();
            loop {
                if state.state.is_terminal() {
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (next, _) = entry
                    .cv
                    .wait_timeout(state, deadline.saturating_duration_since(now))
                    .unwrap_or_else(|p| p.into_inner());
                state = next;
            }
        }
        let survivors: Vec<Arc<Entry>> = active
            .into_iter()
            .filter(|entry| !entry.lock().state.is_terminal())
            .collect();
        for entry in &survivors {
            let _ = entry.tree.terminate(true);
        }
        let kill_deadline = Instant::now() + Duration::from_secs(5);
        for entry in survivors {
            let mut state = entry.lock();
            loop {
                if state.state.is_terminal() {
                    break;
                }
                let now = Instant::now();
                if now >= kill_deadline {
                    break;
                }
                let (next, _) = entry
                    .cv
                    .wait_timeout(state, kill_deadline.saturating_duration_since(now))
                    .unwrap_or_else(|p| p.into_inner());
                state = next;
            }
        }
        Ok(())
    }

    pub fn list(&self) -> Vec<ProcessRecord> {
        let entries: Vec<Arc<Entry>> = {
            let map = self.entries.lock().unwrap_or_else(|p| p.into_inner());
            map.values().cloned().collect()
        };
        let mut records: Vec<ProcessRecord> = entries
            .iter()
            .map(|entry| entry.record(&entry.lock()))
            .collect();
        records.sort_by(|a, b| {
            a.started_at_ms
                .cmp(&b.started_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        records
    }

    /// Deadline enforcement runs on the Engine thread. Never wait for the monitor
    /// here: it may hold the entry lock while awaiting this same Engine's journal.
    pub(crate) fn force_stop_now(&self, id: &str) -> Result<(), SupervisorError> {
        let entry = self.get_entry(id)?;
        let Ok(state) = entry.state.try_lock() else {
            return Ok(()); // maintenance retries until the terminal journal record arrives
        };
        if !state.state.is_terminal() {
            entry.stop_requested.store(true, Ordering::SeqCst);
            entry.tree.terminate(true)?;
        }
        Ok(())
    }

    pub fn record(&self, id: &str) -> Option<ProcessRecord> {
        self.entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .map(|entry| entry.record(&entry.lock()))
    }

    fn get_entry(&self, id: &str) -> Result<Arc<Entry>, SupervisorError> {
        self.entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| SupervisorError::NotFound(id.to_string()))
    }
}

fn monitor_process(
    entry: Arc<Entry>,
    journal: Arc<dyn ProcessJournal>,
    child: platform::PlatformChild,
    active: Arc<AtomicUsize>,
) {
    let exit = match child.wait() {
        Ok(exit) => exit,
        Err(_) => ExitInfo::failed(),
    };
    let stopping = entry.stop_requested.load(Ordering::SeqCst);
    let state = if stopping {
        ProcessState::Stopped
    } else if exit.success {
        ProcessState::Exited
    } else {
        ProcessState::Failed
    };
    finish_entry(&entry, state, exit, now_ms(), &journal, Some(&active));
}

/// Records the terminal transition and wakes waiters. The journal call and
/// terminal state publication happen under the entry lock so a waiter that
/// observes the terminal state also observes journal/active-count completion.
fn finish_entry(
    entry: &Entry,
    state: ProcessState,
    exit: ExitInfo,
    ended_at_ms: i64,
    journal: &Arc<dyn ProcessJournal>,
    active: Option<&Arc<AtomicUsize>>,
) {
    let mut locked = entry.lock();
    if locked.state.is_terminal() {
        return;
    }
    let _ = journal.finished(&entry.id, state, &exit, ended_at_ms);
    locked.state = state;
    locked.exit = Some(exit);
    locked.ended_at_ms = Some(ended_at_ms);
    if let Some(active) = active {
        active.fetch_sub(1, Ordering::SeqCst);
    }
    drop(locked);
    entry.cv.notify_all();
}

/// Runtime journal backed by the Engine thread. Each transition commits its DB
/// update and event atomically through `EngineHandle::emit`-style messages.
///
/// This implementation is intentionally simple: it runs `Store` transactions
/// on the Engine thread by sending commands through the Engine channel. See
/// `EngineMsg::ProcessJournal` in `engine.rs`.
pub struct EngineJournal {
    send: Box<dyn Fn(ProcessJournalOp) -> Result<(), String> + Send + Sync>,
}

pub enum ProcessJournalOp {
    Starting(ProcessRecord),
    Running {
        id: String,
        pid: u32,
        boot_key: Option<String>,
    },
    Finished {
        id: String,
        state: ProcessState,
        exit: ExitInfo,
        ended_at_ms: i64,
    },
    Orphaned(ProcessRecord),
}

impl EngineJournal {
    pub fn new(
        send: Box<dyn Fn(ProcessJournalOp) -> Result<(), String> + Send + Sync>,
    ) -> Self {
        Self { send }
    }

    fn dispatch(&self, op: ProcessJournalOp) -> Result<(), String> {
        (self.send)(op)
    }
}

impl ProcessJournal for EngineJournal {
    fn starting(&self, record: &ProcessRecord) -> Result<(), String> {
        self.dispatch(ProcessJournalOp::Starting(record.clone()))
    }

    fn running(&self, id: &str, pid: u32, boot_key: Option<&str>) -> Result<(), String> {
        self.dispatch(ProcessJournalOp::Running {
            id: id.to_string(),
            pid,
            boot_key: boot_key.map(str::to_string),
        })
    }

    fn finished(
        &self,
        id: &str,
        state: ProcessState,
        exit: &ExitInfo,
        ended_at_ms: i64,
    ) -> Result<(), String> {
        self.dispatch(ProcessJournalOp::Finished {
            id: id.to_string(),
            state,
            exit: exit.clone(),
            ended_at_ms,
        })
    }

    fn orphaned(&self, record: &ProcessRecord) -> Result<(), String> {
        self.dispatch(ProcessJournalOp::Orphaned(record.clone()))
    }
}

/// Startup recovery: marks persisted `starting`/`running` rows as `unknown`
/// and appends one `process.recovered_orphaned` event per row. Never kills any
/// PID, because the PID may have been reused by an unrelated process.
pub fn recover_orphaned_processes(
    store: &mut Store,
    now_ms: i64,
) -> Result<Vec<ProcessRecord>, StoreError> {
    store.write_tx(Actor::runtime(), now_ms, |tx| {
        let rows: Vec<(ProcessRecord, ProcessState)> = {
            let mut stmt = tx.prepare(
                "SELECT id, owner_kind, owner_id, pid, boot_key, spec_json, state, \
                        started_at_ms, ended_at_ms, exit_json \
                 FROM supervised_processes \
                 WHERE state IN ('starting','running') ORDER BY started_at_ms, id",
            )?;
            let mapped = stmt.query_map([], |row| {
                let state_text: String = row.get(6)?;
                let pid: Option<i64> = row.get(3)?;
                let exit_json: Option<String> = row.get(9)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    pid,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    state_text,
                    row.get::<_, i64>(7)?,
                    row.get::<_, Option<i64>>(8)?,
                    exit_json,
                ))
            })?;
            let mut out = Vec::new();
            for row in mapped {
                let (
                    id,
                    owner_kind,
                    owner_id,
                    pid,
                    boot_key,
                    spec_json,
                    state_text,
                    started_at_ms,
                    ended_at_ms,
                    exit_json,
                ) = row?;
                let previous_state = ProcessState::from_db(&state_text).unwrap_or(ProcessState::Unknown);
                let exit = exit_json
                    .as_deref()
                    .and_then(|text| serde_json::from_str::<ExitInfo>(text).ok());
                out.push((
                    ProcessRecord {
                        id,
                        owner_kind,
                        owner_id,
                        pid: pid.and_then(|value| u32::try_from(value).ok()),
                        boot_key,
                        spec_json,
                        state: previous_state,
                        started_at_ms,
                        ended_at_ms,
                        exit,
                    },
                    previous_state,
                ));
            }
            out
        };

        let mut recovered = Vec::new();
        let mut events = Vec::new();
        for (mut record, previous_state) in rows {
            tx.execute(
                "UPDATE supervised_processes SET state='unknown' WHERE id=?1",
                params![record.id],
            )?;
            events.push(NewEvent::new(
                "process.recovered_orphaned",
                json!({
                    "processId": record.id,
                    "pid": record.pid,
                    "previousState": previous_state.as_str(),
                    "ownerKind": record.owner_kind,
                    "ownerId": record.owner_id,
                }),
            ));
            record.state = ProcessState::Unknown;
            record.ended_at_ms = None;
            recovered.push(record);
        }
        // A legacy pause may have stopped a managed loop without recording a
        // resume marker. Recover only the exact stopped binding for that pause;
        // never infer permission to start an orphan or an explicitly stopped loop.
        tx.execute(
            "INSERT OR IGNORE INTO runtime_meta(key,value)
             SELECT 'paused_worker:' || m.id,p.id FROM swarm_members m
             JOIN swarms s ON s.id=m.swarm_id JOIN supervised_processes p ON p.id=m.process_id
             WHERE s.state='paused' AND s.pause_requested_at_ms IS NOT NULL
             AND p.owner_id=m.id AND p.owner_kind='swarm_member' AND p.state='stopped'
             AND p.ended_at_ms>=s.pause_requested_at_ms AND p.started_at_ms<=s.pause_requested_at_ms",
            [],
        )?;
        // Repair pre-upgrade stale process IDs too, before the scheduler can
        // mistake the last heartbeat of a dead loop for a ready worker.
        tx.execute(
            "UPDATE swarm_members SET process_id=NULL, last_heartbeat_ms=NULL, updated_at_ms=?1
             WHERE process_id IS NOT NULL AND NOT EXISTS (
               SELECT 1 FROM supervised_processes p WHERE p.id=swarm_members.process_id
               AND p.owner_kind='swarm_member' AND p.owner_id=swarm_members.id
               AND p.state IN ('starting','running'))",
            params![now_ms],
        )?;
        // A dispatched external action whose runtime died has an unknown outcome;
        // keep it blocked until verified instead of treating it as failed/retryable.
        let dispatched: Vec<(String, Option<String>, Option<String>, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id,swarm_id,task_id,action_kind FROM action_ledger \
                 WHERE state='dispatched' ORDER BY created_at_ms,id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        for (action_id, swarm_id, task_id, action_kind) in dispatched {
            tx.execute(
                "UPDATE action_ledger SET state='unknown', updated_at_ms=?1 \
                 WHERE id=?2 AND state='dispatched'",
                params![now_ms, action_id],
            )?;
            events.push(NewEvent::new(
                "action.reconciled_unknown",
                json!({
                    "actionId": action_id,
                    "swarmId": swarm_id,
                    "taskId": task_id,
                    "actionKind": action_kind,
                    "previousState": "dispatched",
                    "reason": "runtime restarted while action was in flight; verify before retrying",
                }),
            ));
        }
        Ok((recovered, events))
    })
}

/// Returns log file paths for a process id inside `log_dir`.
pub fn log_paths(log_dir: &Path, id: &str) -> (PathBuf, PathBuf) {
    (
        log_dir.join(format!("{id}.out.log")),
        log_dir.join(format!("{id}.err.log")),
    )
}
