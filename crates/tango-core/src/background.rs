//! The Background Center's shared vocabulary: one item model for every kind of background work,
//! plus the small durable coordination file (unread marks, handled receipts, completion policy).
//!
//! This module only models items and coordination state. Existing authorities — `processes`,
//! `bgtask`, the `task` runner, `bgresults` — remain the source of truth for execution.
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

fn job_kind() -> String { "job".into() }
fn is_job(kind: &String) -> bool { kind == "job" }

const STATE_FILE: &str = "background-state.json";
const LOCK_FILE: &str = "background-state.lock";
const STATE_VERSION: u32 = 1;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// What kind of background work an item represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BgKind {
    Process,
    Bg,
    Subagent,
    Task,
}

/// The lifecycle state shown for an item. `Unknown` is only for persisted data that cannot
/// establish a final state; it is never treated as running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BgStatus {
    Running,
    Done,
    Failed,
    Stopped,
    Unknown,
}

/// What a completion should do on the model channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnComplete {
    Notify,
    Continue,
}

/// One unit shown by the Background Center.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BgWorkItem {
    #[serde(default = "job_kind", skip_serializing_if = "is_job")]
    pub resource_kind: String,
    pub uid: String,
    pub id: String,
    pub kind: BgKind,
    pub title: String,
    pub cwd: String,
    pub status: BgStatus,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub pid: Option<u32>,
    pub session_id: Option<String>,
    pub worktree: Option<String>,
    pub log_file: Option<String>,
    pub unread: bool,
    pub on_complete: OnComplete,
}

/// Stable identity of a shell background process: its pid and start time, so a reused pid is a
/// different item and `pN` display ids can restart with the serve.
pub fn process_uid(pid: u32, started_at_ms: u64) -> String {
    format!("process:{pid}:{started_at_ms}")
}

impl BgWorkItem {
    pub fn is_resource(&self) -> bool {
        matches!(self.resource_kind.as_str(), "service" | "watcher" | "persistent")
    }

    /// The protocol JSON shape emitted in serve frames and returned by `background_list`/`show`.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

/// The typed `background` frame serve emits on one live Background Center transition — the
/// same shape for every kind of background work (shell processes, `bg`/`subagent` tasks, `task`
/// workers): `{type: "background", event: "started"|"finished", item: <the item>, pendingReconcile}`.
/// `pendingReconcile` is true when the item's completion policy is [`OnComplete::Continue`] —
/// the model channel still owes the item its reconciliation; the frame only carries the flag.
pub fn background_frame(event: &str, item: &BgWorkItem) -> serde_json::Value {
    json!({
        "type": "background",
        "event": event,
        "item": item.to_json(),
        "pendingReconcile": item.on_complete == OnComplete::Continue,
    })
}

/// Does a live finish deserve the user's attention — i.e. should it be marked unread?
///
/// Only exceptions do; most background work ends quietly in History:
/// - a failure (`✗`) always does — the user has to know something broke;
/// - a `notify` completion does (a shell process started with `onComplete: "notify"`, or a
///   `/bg` task), unless its receipt is already handled;
/// - everything else is quiet: a `continue` result is folded into the model's next prompt, a
///   subagent/task worker writes its summary back into the session, and a stop is the user's
///   own doing.
pub fn finish_needs_attention(item: &BgWorkItem, co: &Coordination) -> bool {
    match item.status {
        BgStatus::Failed => true,
        BgStatus::Done => {
            !matches!(item.kind, BgKind::Task | BgKind::Subagent)
                && co.policy(&item.uid).unwrap_or(item.on_complete) == OnComplete::Notify
                && !co.is_handled(&item.uid)
        }
        _ => false,
    }
}

/// Settle a live finish's unread marker in coordination: mark it only when
/// [`finish_needs_attention`] says so, persist, and return the item carrying the marker the
/// file now holds (a failed save rolls the in-memory marker back, so the frame says read).
pub fn mark_finished(co: &mut Coordination, mut item: BgWorkItem) -> BgWorkItem {
    if finish_needs_attention(&item, co) {
        let _ = co.mark_unread(&item.uid);
    }
    item.unread = co.is_unread(&item.uid);
    item
}

fn iso_ms(ms: u64) -> String {
    crate::session::iso_of(UNIX_EPOCH + Duration::from_millis(ms))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn process_status(exit: Option<i64>, signal: Option<&str>) -> BgStatus {
    if signal.is_some_and(|s| !s.is_empty()) {
        BgStatus::Stopped
    } else if exit == Some(0) {
        BgStatus::Done
    } else {
        BgStatus::Failed
    }
}

/// Project a live shell background process (`processes::BgProcess`) into the unified item
/// model. A running process is `Running`; a finished one is `Stopped` when it was killed by a
/// signal, `Done` on exit 0, `Failed` otherwise. A live row has no end time yet: `ended_at` is
/// always `None` here (`BgProcess` carries no end timestamp) and is filled from the persisted
/// `bgresults` line by [`merge_process_history`] when one exists. The item's completion policy
/// is the process's own `on_complete` (`"notify"` → [`OnComplete::Notify`], anything else →
/// [`OnComplete::Continue`]), so a finished frame's `pendingReconcile` reflects it.
pub fn process_item(p: &crate::processes::BgProcess) -> BgWorkItem {
    let status = if !p.done {
        BgStatus::Running
    } else {
        process_status(p.exit_code.map(i64::from), p.signal.as_deref())
    };
    BgWorkItem {
        resource_kind: p.resource_kind.clone(),
        uid: process_uid(p.pid, p.started_at),
        id: p.id.clone(),
        kind: BgKind::Process,
        title: p.command.clone(),
        cwd: p.cwd.clone(),
        status,
        started_at: iso_ms(p.started_at),
        ended_at: None,
        pid: Some(p.pid),
        session_id: None,
        worktree: None,
        log_file: Some(crate::bgresults::file_for(&p.cwd).to_string_lossy().into_owned()),
        unread: false,
        on_complete: if p.on_complete == "notify" {
            OnComplete::Notify
        } else {
            OnComplete::Continue
        },
    }
}

/// Project a finished shell process for its live `finished` event. Same item as
/// [`process_item`], with `ended_at` stamped at exit time: the event is emitted as the process
/// exits and never goes through [`merge_process_history`], which would otherwise fill the end
/// time from `bgresults`.
pub fn finished_process_item(p: &crate::processes::BgProcess) -> BgWorkItem {
    let mut item = process_item(p);
    item.ended_at = Some(iso_ms(now_ms()));
    item
}

/// Project one persisted `bgresults` line into the unified item model. The line's identity
/// is `process_uid(pid, startedAt)`, the same uid as the live process it came from, so the two
/// collapse into one item in [`merge_process_history`]. A line without a pid or start time has
/// no stable identity and is `Unknown`.
///
/// Malformed or legacy lines (a missing or wrong-typed pid/start time, a pid beyond `u32`)
/// take the best-effort fallback uid `process-result:{id}:{endedAt}`. That uid is not stable
/// across re-records of the same process: two lines with a different `id`/`endedAt` that both
/// lack an identity do not collapse. Such lines are always `Unknown` and never merge into a
/// live item (a live item's uid is `process_uid`, never this form).
pub fn result_item(result: &serde_json::Value) -> BgWorkItem {
    let pid = result.get("pid").and_then(|v| v.as_u64()).and_then(|n| u32::try_from(n).ok());
    let started = result.get("startedAt").and_then(|v| v.as_u64());
    let ended = result.get("endedAt").and_then(|v| v.as_u64());
    let exit = result.get("exit").and_then(|v| v.as_i64());
    let signal = result.get("signal").and_then(|v| v.as_str());
    // The process's completion policy as recorded when it ended; a line without it (older
    // history) defaults to `continue`, the historical default for a shell background process.
    let on_complete = match result.get("onComplete").and_then(|v| v.as_str()) {
        Some("notify") => OnComplete::Notify,
        _ => OnComplete::Continue,
    };
    let cwd = result.get("cwd").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let id = result.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let status = match (pid, started) {
        // A line without a final exit could not establish how the process ended.
        (Some(_), Some(_)) if exit.is_none() && signal.is_none() => BgStatus::Unknown,
        (Some(_), Some(_)) => process_status(exit, signal),
        _ => BgStatus::Unknown,
    };
    let uid = match (pid, started) {
        (Some(pid), Some(started_at)) => process_uid(pid, started_at),
        // Best-effort identity for malformed or legacy lines only; not stable across re-records.
        _ => format!("process-result:{id}:{}", ended.unwrap_or(0)),
    };
    BgWorkItem {
        resource_kind: "job".into(),
        uid,
        id,
        kind: BgKind::Process,
        title: result.get("command").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        log_file: Some(crate::bgresults::file_for(&cwd).to_string_lossy().into_owned()),
        cwd,
        status,
        started_at: started.map(iso_ms).unwrap_or_default(),
        ended_at: ended.map(iso_ms),
        pid,
        session_id: None,
        worktree: None,
        unread: false,
        on_complete,
    }
}

/// Combine live processes with the persisted history (`bgresults::read`) into one list, one
/// item per uid. A history line whose uid matches a live item fills in that item's `ended_at`
/// (and, when the live row still says running but history recorded an exit, its final status);
/// a history line with no live counterpart becomes its own item. Live items keep their order,
/// history-only items follow in history order. Coordination (unread, policy) is applied later,
/// so `unread` stays false here.
pub fn merge_process_history(live: Vec<BgWorkItem>, results: Vec<serde_json::Value>) -> Vec<BgWorkItem> {
    let mut items = live;
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    for (i, item) in items.iter().enumerate() {
        index.entry(item.uid.clone()).or_insert(i);
    }
    for result in &results {
        let projected = result_item(result);
        if let Some(&i) = index.get(&projected.uid) {
            let item = &mut items[i];
            if item.ended_at.is_none() {
                item.ended_at = projected.ended_at;
            }
            if item.status == BgStatus::Running && projected.status != BgStatus::Unknown {
                item.status = projected.status;
            }
        } else if !index.contains_key(&projected.uid) {
            index.insert(projected.uid.clone(), items.len());
            items.push(projected);
        }
    }
    items
}

/// Project one row of the `bg` task registry (`bgtask::read_all`) into the unified item model.
/// A row without `parent` is the `bg` tool's background prompt (`Bg`); a row with `parent` is a
/// registered sub-agent (`Subagent`). Both report their completion to the model channel.
/// `worktree` wins as the cwd (the task runs there), falling back to `cwd`. The registry never
/// records an unread marker; coordination owns that.
pub fn registry_item(t: &serde_json::Value) -> BgWorkItem {
    let s = |k: &str| t.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let kind = match t.get("parent").and_then(|v| v.as_str()) {
        Some(_) => BgKind::Subagent,
        None => BgKind::Bg,
    };
    let status = match t.get("status").and_then(|v| v.as_str()) {
        Some("running") => BgStatus::Running,
        Some("done") => BgStatus::Done,
        Some("failed") => BgStatus::Failed,
        Some("stopped") => BgStatus::Stopped,
        _ => BgStatus::Unknown,
    };
    let id = s("id");
    let worktree = t.get("worktree").and_then(|v| v.as_str()).map(String::from);
    let cwd = match worktree {
        Some(_) => s("worktree"),
        None => s("cwd"),
    };
    let pid = t
        .get("pid")
        .and_then(|v| v.as_i64())
        .and_then(|n| u32::try_from(n).ok());
    BgWorkItem {
        resource_kind: "job".into(),
        uid: format!("task:{id}"),
        id,
        kind,
        title: match t.get("prompt").and_then(|v| v.as_str()).filter(|p| !p.is_empty()) {
            Some(p) => p.to_string(),
            None => s("name"),
        },
        cwd,
        status,
        started_at: s("startedAt"),
        ended_at: t.get("endedAt").and_then(|v| v.as_str()).map(String::from),
        pid,
        session_id: t.get("sessionId").and_then(|v| v.as_str()).map(String::from),
        worktree,
        log_file: t.get("logFile").and_then(|v| v.as_str()).map(String::from),
        unread: false,
        on_complete: OnComplete::Notify,
    }
}

/// Project a persisted `task` worker session's meta line into the unified item model. A session
/// file is history, not evidence of a live worker, so the status is always `Unknown`; a worker
/// that is still running is overlaid from the live book by [`merge_workers`]. Its identity pairs
/// the parent session with the worker's own session id, and its log is that session's transcript.
pub fn worker_session_item(meta: &serde_json::Value) -> BgWorkItem {
    let s = |k: &str| meta.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let parent = s("parent");
    let id = s("id");
    let log = crate::paths::sessions_dir().join(format!("{id}.jsonl"));
    BgWorkItem {
        resource_kind: "job".into(),
        uid: format!("worker:{parent}:{id}"),
        id: id.clone(),
        kind: BgKind::Task,
        title: s("name"),
        cwd: s("cwd"),
        status: BgStatus::Unknown,
        started_at: s("createdAt"),
        ended_at: None,
        pid: None,
        session_id: Some(id),
        worktree: None,
        log_file: Some(log.to_string_lossy().into_owned()),
        unread: false,
        on_complete: OnComplete::Notify,
    }
}

/// Combine live `task` workers with persisted worker sessions. A live worker replaces the history
/// row with the same session id (whatever parent uid either carries), so a worker is never shown
/// twice; live workers keep their order and history-only rows follow. History rows sharing a
/// session id seen live are dropped, and duplicate history rows are kept as they came.
pub fn merge_workers(
    live: &BTreeMap<String, BgWorkItem>,
    sessions: Vec<BgWorkItem>,
) -> Vec<BgWorkItem> {
    let live_keys: std::collections::BTreeSet<&str> = live
        .values()
        .filter_map(|w| w.session_id.as_deref().or(Some(w.id.as_str())))
        .collect();
    let mut items: Vec<BgWorkItem> = live.values().cloned().collect();
    for row in sessions {
        let key = row.session_id.as_deref().unwrap_or(row.id.as_str());
        if !live_keys.contains(key) {
            items.push(row);
        }
    }
    items
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Entry {
    #[serde(default)]
    unread: bool,
    #[serde(rename = "handledAt", default, skip_serializing_if = "Option::is_none")]
    handled_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    policy: Option<OnComplete>,
    /// Unknown fields from a newer minor writer are kept, not reinterpreted or dropped.
    #[serde(flatten, default)]
    extra: BTreeMap<String, serde_json::Value>,
}

impl Entry {
    fn is_empty(&self) -> bool {
        !self.unread && self.handled_at.is_none() && self.policy.is_none() && self.extra.is_empty()
    }
}

fn default_version() -> u32 {
    STATE_VERSION
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct State {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    items: BTreeMap<String, Entry>,
    /// Unknown top-level fields are preserved across saves.
    #[serde(flatten, default)]
    extra: BTreeMap<String, serde_json::Value>,
}

impl Default for State {
    fn default() -> Self {
        State {
            version: default_version(),
            items: BTreeMap::new(),
            extra: BTreeMap::new(),
        }
    }
}

/// Which fields of one uid this instance changed since its last successful save.
#[derive(Clone, Copy, Debug, Default)]
struct Dirty {
    unread: bool,
    policy: bool,
    handled_at: bool,
}

impl Dirty {
    fn any(self) -> bool {
        self.unread || self.policy || self.handled_at
    }
}

enum DiskState {
    Missing,
    Valid(State),
    Corrupt(Vec<u8>),
    Unsupported(u32),
}

enum ParseFailure {
    Corrupt,
    Unsupported(u32),
}

fn parse_state(bytes: &[u8]) -> Result<State, ParseFailure> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| ParseFailure::Corrupt)?;
    let version = match value.get("version") {
        None => STATE_VERSION,
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(ParseFailure::Corrupt)?,
    };
    if version > STATE_VERSION {
        return Err(ParseFailure::Unsupported(version));
    }
    serde_json::from_value(value).map_err(|_| ParseFailure::Corrupt)
}

fn read_disk_state(path: &Path) -> io::Result<DiskState> {
    match std::fs::read(path) {
        Ok(bytes) => match parse_state(&bytes) {
            Ok(state) => Ok(DiskState::Valid(state)),
            Err(ParseFailure::Corrupt) => Ok(DiskState::Corrupt(bytes)),
            Err(ParseFailure::Unsupported(v)) => Ok(DiskState::Unsupported(v)),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(DiskState::Missing),
        Err(e) => Err(e),
    }
}

/// Per-uid coordination state persisted at `<root>/background-state.json`: unread marker,
/// handled receipt timestamp, and explicit completion policy.
///
/// A missing or corrupt file loads as empty coordination. Writes are atomic, owner-only
/// (`0600` on Unix), serialized across processes by `<root>/background-state.lock`, and merged
/// per uid and per field with what is on disk so concurrent serve processes do not lose each
/// other's updates. A corrupt file is backed up to `background-state.json.corrupt` before the
/// next save replaces it; a file with a `version` newer than 1 is never overwritten and saves
/// against it fail.
pub struct Coordination {
    root: PathBuf,
    state: State,
    dirty: BTreeMap<String, Dirty>,
    recovered: bool,
}

impl Coordination {
    /// Load coordination from `<root>/background-state.json`. Missing files load as empty
    /// coordination. Corrupt or unsupported-version files recover to empty coordination for
    /// reads; see [`Coordination::recovered`] for how to tell, and the type docs for what the
    /// next save does to each.
    pub fn load(root: &Path) -> Coordination {
        let path = root.join(STATE_FILE);
        let mut recovered = false;
        let state = match std::fs::read(&path) {
            Ok(bytes) => match parse_state(&bytes) {
                Ok(state) => state,
                Err(ParseFailure::Corrupt) | Err(ParseFailure::Unsupported(_)) => {
                    recovered = true;
                    State::default()
                }
            },
            Err(_) => State::default(),
        };
        Coordination {
            root: root.to_path_buf(),
            state,
            dirty: BTreeMap::new(),
            recovered,
        }
    }

    /// True when [`load`](Coordination::load) found a corrupt or unsupported-version file and
    /// fell back to empty coordination for reads. A corrupt file is backed up to
    /// `background-state.json.corrupt` before the next save replaces it; an unsupported-version
    /// file is never overwritten.
    pub fn recovered(&self) -> bool {
        self.recovered
    }

    pub fn is_unread(&self, uid: &str) -> bool {
        self.state.items.get(uid).map(|e| e.unread).unwrap_or(false)
    }

    pub fn is_handled(&self, uid: &str) -> bool {
        self.state
            .items
            .get(uid)
            .map(|e| e.handled_at.is_some())
            .unwrap_or(false)
    }

    pub fn policy(&self, uid: &str) -> Option<OnComplete> {
        self.state.items.get(uid).and_then(|e| e.policy)
    }

    /// Set the unread marker in memory. Nothing is persisted until [`save`](Coordination::save)
    /// is called (or a later [`mark_handled`](Coordination::mark_handled) succeeds).
    pub fn set_unread(&mut self, uid: &str, unread: bool) {
        self.state.items.entry(uid.to_string()).or_default().unread = unread;
        self.dirty.entry(uid.to_string()).or_default().unread = true;
        self.prune(uid);
    }

    /// The uids currently marked unread, sorted, without assembling the Background Center list.
    pub fn unread_uids(&self) -> Vec<String> {
        self.state
            .items
            .iter()
            .filter(|(_, e)| e.unread)
            .map(|(uid, _)| uid.clone())
            .collect()
    }

    /// Mark `uid` unread and persist immediately (a live finish). Idempotent: marking an
    /// already-unread uid just persists again.
    ///
    /// On a save failure nothing changes in memory either: the unread flag stays as it was,
    /// and a restored marker stays pending so a later save re-persists it. Other pending
    /// [`set_unread`] / [`set_policy`] changes are persisted by this call too, and stay
    /// pending if it fails.
    ///
    /// [`set_unread`]: Coordination::set_unread
    /// [`set_policy`]: Coordination::set_policy
    pub fn mark_unread(&mut self, uid: &str) -> io::Result<()> {
        let prev_entry = self.state.items.get(uid).cloned();
        let prev_dirty = self.dirty.get(uid).copied().unwrap_or_default();
        self.set_unread(uid, true);
        match self.save() {
            Ok(()) => Ok(()),
            Err(e) => {
                let restored = prev_entry.is_some();
                match prev_entry {
                    Some(entry) => {
                        self.state.items.insert(uid.to_string(), entry);
                    }
                    None => {
                        self.state.items.remove(uid);
                    }
                }
                let mut d = self.dirty.get(uid).copied().unwrap_or_default();
                // Keep the restored entry pending so the next save writes it back rather
                // than trusting disk state the failed save may not have kept; a missing
                // entry has nothing to re-persist for unread.
                d.unread = prev_dirty.unread || restored;
                if d.any() {
                    self.dirty.insert(uid.to_string(), d);
                } else {
                    self.dirty.remove(uid);
                }
                Err(e)
            }
        }
    }

    /// Clear the unread marker for each of `uids` and persist immediately.
    ///
    /// On a save failure nothing changes in memory either: every uid's unread flag stays as it
    /// was, and a restored marker stays pending so a later save re-persists it instead of
    /// flushing the failed clear. Other pending [`set_unread`] / [`set_policy`] changes are
    /// persisted by this call too, and stay pending if it fails.
    ///
    /// [`set_unread`]: Coordination::set_unread
    /// [`set_policy`]: Coordination::set_policy
    pub fn clear_unread(&mut self, uids: &[String]) -> io::Result<()> {
        let mut prev: Vec<(String, Option<Entry>, Dirty)> = Vec::with_capacity(uids.len());
        for uid in uids {
            let prev_entry = self.state.items.get(uid).cloned();
            let prev_dirty = self.dirty.get(uid).copied().unwrap_or_default();
            self.set_unread(uid, false);
            prev.push((uid.clone(), prev_entry, prev_dirty));
        }
        match self.save() {
            Ok(()) => Ok(()),
            Err(e) => {
                for (uid, prev_entry, prev_dirty) in prev.into_iter().rev() {
                    let restored = prev_entry.is_some();
                    match prev_entry {
                        Some(entry) => {
                            self.state.items.insert(uid.clone(), entry);
                        }
                        None => {
                            self.state.items.remove(&uid);
                        }
                    }
                    let mut d = self.dirty.get(&uid).copied().unwrap_or_default();
                    // Keep the restored marker pending so the next save writes it back rather
                    // than trusting disk state the failed save may not have kept.
                    d.unread = prev_dirty.unread || restored;
                    if d.any() {
                        self.dirty.insert(uid, d);
                    } else {
                        self.dirty.remove(&uid);
                    }
                }
                Err(e)
            }
        }
    }

    /// Set (or with `None`, clear) the completion policy in memory. Nothing is persisted until
    /// [`save`](Coordination::save) is called (or a later
    /// [`mark_handled`](Coordination::mark_handled) succeeds).
    pub fn set_policy(&mut self, uid: &str, policy: impl Into<Option<OnComplete>>) {
        self.state.items.entry(uid.to_string()).or_default().policy = policy.into();
        self.dirty.entry(uid.to_string()).or_default().policy = true;
        self.prune(uid);
    }

    /// Record that the completion for `uid` was handled at `at` and persist immediately.
    ///
    /// On a save failure nothing changes in memory either: `is_handled(uid)` stays as it was, so
    /// a failed receipt is not mistaken for a stored one. Other pending [`set_unread`] /
    /// [`set_policy`] changes are persisted by this call too, and stay pending if it fails.
    ///
    /// [`set_unread`]: Coordination::set_unread
    /// [`set_policy`]: Coordination::set_policy
    pub fn mark_handled(&mut self, uid: &str, at: impl Into<String>) -> io::Result<()> {
        let at = at.into();
        let prev_entry = self.state.items.get(uid).cloned();
        let prev_dirty = self.dirty.get(uid).copied().unwrap_or_default();
        self.state
            .items
            .entry(uid.to_string())
            .or_default()
            .handled_at = Some(at);
        self.dirty.entry(uid.to_string()).or_default().handled_at = true;
        match self.save() {
            Ok(()) => Ok(()),
            Err(e) => {
                match prev_entry {
                    Some(entry) => {
                        self.state.items.insert(uid.to_string(), entry);
                    }
                    None => {
                        self.state.items.remove(uid);
                    }
                }
                let mut d = self.dirty.get(uid).copied().unwrap_or_default();
                d.handled_at = prev_dirty.handled_at;
                if d.any() {
                    self.dirty.insert(uid.to_string(), d);
                } else {
                    self.dirty.remove(uid);
                }
                Err(e)
            }
        }
    }

    /// Merge pending changes into the file on disk and persist atomically.
    ///
    /// The whole read-merge-write runs under an exclusive interprocess lock on
    /// `<root>/background-state.lock`. Only fields changed through this instance since the last
    /// successful save are applied, per uid and per field, so another process's updates to other
    /// uids or other fields survive. Unknown fields in the file are preserved. A `version`
    /// greater than 1 in memory or on disk is rejected with [`io::ErrorKind::InvalidData`]
    /// without touching the file. On success the in-memory state becomes the merged result.
    pub fn save(&mut self) -> io::Result<()> {
        if self.state.version > STATE_VERSION {
            return Err(unsupported_error(self.state.version));
        }
        std::fs::create_dir_all(&self.root)?;
        let path = self.root.join(STATE_FILE);
        let lock = open_lock_file(&self.root.join(LOCK_FILE))?;
        lock.lock()?;

        let disk = match read_disk_state(&path)? {
            DiskState::Missing => State::default(),
            DiskState::Valid(state) => state,
            DiskState::Unsupported(v) => return Err(unsupported_error(v)),
            DiskState::Corrupt(bytes) => {
                // Keep the unreadable original before replacing it. If the backup cannot be
                // written, do not replace the file.
                write_corrupt_backup(&path.with_extension("json.corrupt"), &bytes)?;
                State::default()
            }
        };

        let merged = self.merge_into(disk);
        let mut text = serde_json::to_string_pretty(&merged)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        text.push('\n');
        write_atomic_private(&self.root, &path, text.as_bytes())?;

        self.state = merged;
        self.dirty.clear();
        Ok(())
    }

    /// Apply only the dirty fields of this instance onto `disk`.
    fn merge_into(&self, mut disk: State) -> State {
        disk.version = STATE_VERSION;
        for (k, v) in &self.state.extra {
            disk.extra.entry(k.clone()).or_insert_with(|| v.clone());
        }
        for (uid, d) in &self.dirty {
            let local = self.state.items.get(uid);
            let mut entry = disk.items.get(uid).cloned().unwrap_or_default();
            if let Some(local) = local {
                for (k, v) in &local.extra {
                    entry.extra.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
            if d.unread {
                entry.unread = local.map(|e| e.unread).unwrap_or(false);
            }
            if d.policy {
                entry.policy = local.and_then(|e| e.policy);
            }
            if d.handled_at {
                entry.handled_at = local.and_then(|e| e.handled_at.clone());
            }
            if entry.is_empty() {
                disk.items.remove(uid);
            } else {
                disk.items.insert(uid.clone(), entry);
            }
        }
        disk
    }

    /// Drop an entry that carries no state, so cleared uids do not accumulate.
    fn prune(&mut self, uid: &str) {
        if let Some(e) = self.state.items.get(uid) {
            if e.is_empty() {
                self.state.items.remove(uid);
            }
        }
    }
}

fn unsupported_error(version: u32) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{STATE_FILE} has unsupported version {version} (supported: {STATE_VERSION})"),
    )
}

/// Open the lock file for exclusive locking: created owner-only on Unix, or opened if an earlier
/// process already created it. The file is never deleted while processes may wait on it.
fn open_lock_file(path: &Path) -> io::Result<File> {
    for _ in 0..4 {
        match open_private_new(path) {
            Ok(file) => return Ok(file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let mut opts = OpenOptions::new();
                opts.read(true).write(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                match opts.open(path) {
                    Ok(file) => return Ok(file),
                    // Removed between create and open: recreate it.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::Other,
        format!("could not open lock file {}", path.display()),
    ))
}

/// Create a new owner-only file. Never truncates or follows an existing path.
fn open_private_new(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Write a temp file owner-only, with a process-unique name, then rename it over `path`.
/// The temp file is removed on any failure after creation.
pub(crate) fn write_atomic_private(root: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut attempt = 0u32;
    let (tmp, mut file) = loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let tmp = root.join(format!("{STATE_FILE}.{}.{seq}.tmp", std::process::id()));
        match open_private_new(&tmp) {
            Ok(file) => break (tmp, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 32 => {
                attempt += 1;
                continue;
            }
            Err(e) => return Err(e),
        }
    };
    let written = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        crate::fs_retry::rename_retry(&tmp, path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Preserve the unreadable original before a replacement write. An existing backup is kept as
/// the earliest original; a partial backup from a failed write is removed.
fn write_corrupt_backup(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = match open_private_new(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            // An earlier backup already preserves an original; anything else at that path
            // (a directory, say) is not a backup, so do not replace the state file.
            if path.is_file() {
                return Ok(());
            }
            return Err(e);
        }
        Err(e) => return Err(e),
    };
    let written = file.write_all(bytes).and_then(|_| file.sync_all());
    if let Err(e) = written {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root =
            std::env::temp_dir().join(format!("tango-bg-{name}-{}-{nonce}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn process_uid_does_not_collide_when_p_ids_are_reused() {
        let first = process_uid(42, 1000);
        let reused = process_uid(42, 1001);
        assert_eq!(first, "process:42:1000");
        assert_ne!(first, reused);
        assert_ne!(process_uid(43, 1000), first);
    }

    #[test]
    fn finish_needs_attention_truth_table() {
        let root = temp_root("attention");
        let mut co = Coordination::load(&root);
        let item = |uid: &str, kind: BgKind, status: BgStatus, on: OnComplete| BgWorkItem {
            resource_kind: "job".into(),
            uid: uid.to_string(),
            id: "p1".into(),
            kind,
            title: "x".into(),
            cwd: "/repo".into(),
            status,
            started_at: "2026-12-19T00:00:00.000Z".into(),
            ended_at: None,
            pid: Some(1),
            session_id: None,
            worktree: None,
            log_file: None,
            unread: false,
            on_complete: on,
        };
        // failures always ask for attention, whatever the kind or policy
        assert!(finish_needs_attention(&item("a", BgKind::Process, BgStatus::Failed, OnComplete::Continue), &co));
        assert!(finish_needs_attention(&item("b", BgKind::Task, BgStatus::Failed, OnComplete::Notify), &co));
        // done: only an unhandled notify process/bg asks; continue, task/subagent and stop are quiet
        assert!(finish_needs_attention(&item("c", BgKind::Process, BgStatus::Done, OnComplete::Notify), &co));
        assert!(finish_needs_attention(&item("d", BgKind::Bg, BgStatus::Done, OnComplete::Notify), &co));
        assert!(!finish_needs_attention(&item("e", BgKind::Process, BgStatus::Done, OnComplete::Continue), &co));
        assert!(!finish_needs_attention(&item("f", BgKind::Task, BgStatus::Done, OnComplete::Notify), &co));
        assert!(!finish_needs_attention(&item("g", BgKind::Subagent, BgStatus::Done, OnComplete::Notify), &co));
        assert!(!finish_needs_attention(&item("h", BgKind::Process, BgStatus::Stopped, OnComplete::Notify), &co));
        assert!(!finish_needs_attention(&item("i", BgKind::Bg, BgStatus::Unknown, OnComplete::Notify), &co));
        // an explicit coordination policy wins over the item's own default
        co.set_policy("e", Some(OnComplete::Notify));
        co.save().unwrap();
        assert!(finish_needs_attention(&item("e", BgKind::Process, BgStatus::Done, OnComplete::Continue), &co));
        // an already-handled receipt is not news
        co.mark_handled("e", "2026-12-19T01:00:00.000Z").unwrap();
        assert!(!finish_needs_attention(&item("e", BgKind::Process, BgStatus::Done, OnComplete::Continue), &co));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn coordination_round_trips_unread_policy_and_receipts() {
        let root = temp_root("roundtrip");
        let uid = "process:42:1000";
        let other = "process:7:2000";

        let mut co = Coordination::load(&root);
        assert!(!co.is_unread(uid));
        assert!(!co.is_handled(uid));
        assert_eq!(co.policy(uid), None);

        co.set_unread(uid, true);
        co.set_policy(uid, Some(OnComplete::Notify));
        co.save().unwrap();

        let state_path = root.join("background-state.json");
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
        assert_eq!(raw["items"][uid]["policy"], json!("notify"));
        assert_eq!(raw["items"][uid]["unread"], json!(true));

        let mut reloaded = Coordination::load(&root);
        assert!(reloaded.is_unread(uid));
        assert!(!reloaded.is_unread(other));
        assert_eq!(reloaded.policy(uid), Some(OnComplete::Notify));
        assert_eq!(reloaded.policy(other), None);
        assert!(!reloaded.is_handled(uid));

        reloaded.mark_handled(uid, "2026-12-18T01:02:03Z").unwrap();

        let after = Coordination::load(&root);
        assert!(after.is_handled(uid));
        assert!(!after.is_handled(other));
        assert!(after.is_unread(uid));
        assert_eq!(after.policy(uid), Some(OnComplete::Notify));

        // Only the final state file and the persistent lock remain: the atomic write leaves
        // no tmp file behind, and the lock file is never unlinked (unlinking races waiters).
        let mut names: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "background-state.json".to_string(),
                "background-state.lock".to_string()
            ]
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_coordination_is_recoverable() {
        let root = temp_root("corrupt");
        std::fs::write(root.join("background-state.json"), "not-json").unwrap();
        let co = Coordination::load(&root);
        assert!(!co.is_unread("process:1:1"));
        assert!(!co.is_handled("process:1:1"));
        assert_eq!(co.policy("process:1:1"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_coordination_loads_empty_and_saves() {
        let root = temp_root("missing");
        let child = root.join("nested");
        let mut co = Coordination::load(&child);
        co.set_unread("process:9:9", true);
        co.save().unwrap();
        let again = Coordination::load(&child);
        assert!(again.is_unread("process:9:9"));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn full_item() -> BgWorkItem {
        BgWorkItem {
            resource_kind: "job".into(),
            uid: "process:42:1000".into(),
            id: "p1".into(),
            kind: BgKind::Process,
            title: "cargo test".into(),
            cwd: "/tmp/project".into(),
            status: BgStatus::Running,
            started_at: "2026-12-18T00:00:00Z".into(),
            ended_at: None,
            pid: Some(42),
            session_id: None,
            worktree: None,
            log_file: Some("/tmp/project/.tango/p1.log".into()),
            unread: false,
            on_complete: OnComplete::Continue,
        }
    }

    #[test]
    fn bg_work_item_to_json_emits_all_protocol_fields() {
        let v = full_item().to_json();
        assert_eq!(
            v,
            json!({
                "uid": "process:42:1000",
                "id": "p1",
                "kind": "process",
                "title": "cargo test",
                "cwd": "/tmp/project",
                "status": "running",
                "startedAt": "2026-12-18T00:00:00Z",
                "endedAt": null,
                "pid": 42,
                "sessionId": null,
                "worktree": null,
                "logFile": "/tmp/project/.tango/p1.log",
                "unread": false,
                "onComplete": "continue",
            })
        );

        let finished = BgWorkItem {
            resource_kind: "job".into(),
            uid: "task:bg-abc".into(),
            id: "bg-abc".into(),
            kind: BgKind::Bg,
            title: "nightly".into(),
            cwd: "/work".into(),
            status: BgStatus::Done,
            started_at: "2026-12-18T00:00:00Z".into(),
            ended_at: Some("2026-12-18T00:05:00Z".into()),
            pid: None,
            session_id: Some("session-7".into()),
            worktree: Some("/work/.tango/worktrees/bg-abc".into()),
            log_file: None,
            unread: true,
            on_complete: OnComplete::Notify,
        };
        let fv = finished.to_json();
        assert_eq!(fv["uid"], json!("task:bg-abc"));
        assert_eq!(fv["kind"], json!("bg"));
        assert_eq!(fv["status"], json!("done"));
        assert_eq!(fv["endedAt"], json!("2026-12-18T00:05:00Z"));
        assert_eq!(fv["pid"], json!(null));
        assert_eq!(fv["sessionId"], json!("session-7"));
        assert_eq!(fv["worktree"], json!("/work/.tango/worktrees/bg-abc"));
        assert_eq!(fv["logFile"], json!(null));
        assert_eq!(fv["unread"], json!(true));
        assert_eq!(fv["onComplete"], json!("notify"));
    }

    #[test]
    fn enums_serialize_lowercase() {
        for (kind, text) in [
            (BgKind::Process, "\"process\""),
            (BgKind::Bg, "\"bg\""),
            (BgKind::Subagent, "\"subagent\""),
            (BgKind::Task, "\"task\""),
        ] {
            assert_eq!(serde_json::to_string(&kind).unwrap(), text);
        }
        for (status, text) in [
            (BgStatus::Running, "\"running\""),
            (BgStatus::Done, "\"done\""),
            (BgStatus::Failed, "\"failed\""),
            (BgStatus::Stopped, "\"stopped\""),
            (BgStatus::Unknown, "\"unknown\""),
        ] {
            assert_eq!(serde_json::to_string(&status).unwrap(), text);
        }
        assert_eq!(
            serde_json::to_string(&OnComplete::Notify).unwrap(),
            "\"notify\""
        );
        assert_eq!(
            serde_json::to_string(&OnComplete::Continue).unwrap(),
            "\"continue\""
        );
    }

    #[test]
    fn mark_handled_rolls_back_in_memory_when_save_fails() {
        let base = temp_root("mark-fail");
        let root_file = base.join("not-a-directory");
        std::fs::write(&root_file, "x").unwrap();

        let mut co = Coordination::load(&root_file);
        assert!(!co.is_handled("process:1:1"));
        let err = co
            .mark_handled("process:1:1", "2026-12-18T01:02:03Z")
            .unwrap_err();
        assert!(
            matches!(
                err.kind(),
                io::ErrorKind::AlreadyExists | io::ErrorKind::NotADirectory
            ),
            "unexpected error kind: {:?}",
            err.kind()
        );

        // In-memory state must not claim the receipt was stored.
        assert!(!co.is_handled("process:1:1"));
        assert!(!co.is_unread("process:1:1"));
        assert_eq!(co.policy("process:1:1"), None);

        // No temporary or lock files leak next to the failed root.
        let mut names: Vec<String> = std::fs::read_dir(&base)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec!["not-a-directory".to_string()]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn two_coordinations_merging_different_uids_lose_neither() {
        let root = temp_root("merge-uids");
        let mut first = Coordination::load(&root);
        let mut second = Coordination::load(&root);

        first.set_unread("process:1:1", true);
        first.save().unwrap();

        second.set_unread("process:2:2", true);
        second.set_policy("process:2:2", Some(OnComplete::Continue));
        second.save().unwrap();

        let reloaded = Coordination::load(&root);
        assert!(reloaded.is_unread("process:1:1"));
        assert!(reloaded.is_unread("process:2:2"));
        assert_eq!(reloaded.policy("process:2:2"), Some(OnComplete::Continue));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn independent_fields_on_the_same_uid_are_merged() {
        let root = temp_root("merge-fields");
        let uid = "process:5:500";
        let mut reader = Coordination::load(&root);
        let mut handler = Coordination::load(&root);

        reader.set_unread(uid, true);
        reader.set_policy(uid, Some(OnComplete::Notify));
        reader.save().unwrap();

        // `handler` loaded before reader saved and only knows about handledAt.
        handler.mark_handled(uid, "2026-12-18T02:03:04Z").unwrap();

        let reloaded = Coordination::load(&root);
        assert!(reloaded.is_unread(uid));
        assert_eq!(reloaded.policy(uid), Some(OnComplete::Notify));
        assert!(reloaded.is_handled(uid));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_savers_do_not_lose_each_others_updates() {
        let root = temp_root("merge-concurrent");
        let mut handles = Vec::new();
        for worker in 0..2 {
            let root = root.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..20 {
                    let uid = format!("process:{worker}:{i}");
                    let mut co = Coordination::load(&root);
                    co.set_unread(&uid, true);
                    co.save().unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let reloaded = Coordination::load(&root);
        for worker in 0..2 {
            for i in 0..20 {
                assert!(
                    reloaded.is_unread(&format!("process:{worker}:{i}")),
                    "lost update for worker {worker} uid {i}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn version_newer_than_one_is_never_overwritten() {
        let root = temp_root("future-version");
        let path = root.join("background-state.json");
        let original = r#"{"version":2,"items":{"process:1:1":{"unread":true}},"future":true}"#;
        std::fs::write(&path, original).unwrap();

        let mut co = Coordination::load(&root);
        assert!(co.recovered());
        assert!(!co.is_unread("process:1:1"));
        co.set_unread("process:2:2", true);
        let err = co.save().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert!(!root.join("background-state.json.corrupt").exists());

        // An in-memory unsupported version is also rejected without touching disk.
        let err = co
            .mark_handled("process:3:3", "2026-12-18T00:00:00Z")
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(!co.is_handled("process:3:3"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_file_is_backed_up_before_replacement() {
        let root = temp_root("corrupt-backup");
        let path = root.join("background-state.json");
        let original = "{ this is not json";
        std::fs::write(&path, original).unwrap();

        let mut co = Coordination::load(&root);
        assert!(co.recovered());
        assert!(!co.is_unread("process:1:1"));
        co.set_unread("process:1:1", true);
        co.save().unwrap();

        let backup = root.join("background-state.json.corrupt");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);

        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["version"], json!(1));
        assert_eq!(raw["items"]["process:1:1"]["unread"], json!(true));

        let reloaded = Coordination::load(&root);
        assert!(!reloaded.recovered());
        assert!(reloaded.is_unread("process:1:1"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unknown_fields_survive_a_save() {
        let root = temp_root("unknown-fields");
        let path = root.join("background-state.json");
        std::fs::write(
            &path,
            r#"{"version":1,"items":{"process:1:1":{"unread":true,"note":"keep"}},"future":{"x":1}}"#,
        )
        .unwrap();

        let mut co = Coordination::load(&root);
        co.set_unread("process:2:2", true);
        co.save().unwrap();

        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["version"], json!(1));
        assert_eq!(raw["future"], json!({"x": 1}));
        assert_eq!(raw["items"]["process:1:1"]["unread"], json!(true));
        assert_eq!(raw["items"]["process:1:1"]["note"], json!("keep"));
        assert_eq!(raw["items"]["process:2:2"]["unread"], json!(true));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unread_false_and_policy_none_prune_the_entry() {
        let root = temp_root("prune");
        let path = root.join("background-state.json");
        let uid = "process:8:800";

        let mut co = Coordination::load(&root);
        co.set_unread(uid, true);
        co.set_policy(uid, Some(OnComplete::Notify));
        co.save().unwrap();

        let mut co = Coordination::load(&root);
        co.set_unread(uid, false);
        co.set_policy(uid, None);
        co.save().unwrap();

        assert!(!co.is_unread(uid));
        assert_eq!(co.policy(uid), None);
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(raw["items"].get(uid).is_none());

        let reloaded = Coordination::load(&root);
        assert!(!reloaded.is_unread(uid));
        assert_eq!(reloaded.policy(uid), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn raw_json_uses_version_one_and_camel_case_handled_at() {
        let root = temp_root("raw-json");
        let path = root.join("background-state.json");
        let uid = "process:42:1000";
        let at = "2026-12-18T03:04:05Z";

        let mut co = Coordination::load(&root);
        co.mark_handled(uid, at).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        let raw: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(raw["version"], json!(1));
        assert_eq!(raw["items"][uid]["handledAt"], json!(at));
        assert!(raw["items"][uid].get("handled_at").is_none());
        assert!(text.contains("\"version\": 1"));
        assert!(text.contains("\"handledAt\""));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_file_loads_initial_predicates_without_creating_it() {
        let root = temp_root("missing-predicates");
        let nested = root.join("does-not-exist");

        let co = Coordination::load(&nested);
        assert!(!co.recovered());
        assert!(!co.is_unread("process:1:1"));
        assert!(!co.is_handled("process:1:1"));
        assert_eq!(co.policy("process:1:1"), None);
        assert!(!nested.join("background-state.json").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn state_file_is_owner_only_on_unix() {
        use std::os::unix::fs::PermissionsExt;

        let root = temp_root("mode");
        let mut co = Coordination::load(&root);
        co.set_unread("process:1:1", true);
        co.save().unwrap();

        let state_mode = std::fs::metadata(root.join("background-state.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(state_mode, 0o600);

        let lock_mode = std::fs::metadata(root.join("background-state.lock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(lock_mode, 0o600);
        let _ = std::fs::remove_dir_all(&root);
    }
    fn proc(id: &str, pid: u32, started_at: u64) -> crate::processes::BgProcess {
        crate::processes::BgProcess {
            id: id.into(),
            pid,
            command: "cargo test".into(),
            cwd: "/tmp/project".into(),
            started_at,
            exit_code: None,
            signal: None,
            done: false,
            output: String::new(),
            dropped: 0,
            on_complete: "continue".into(),
            resource_kind: "job".into(),
            depends_on: Vec::new(),
        }
    }

    fn result_line(id: &str, pid: u32, started_at: u64, exit: Option<i32>, signal: Option<&str>, ended_at: u64) -> serde_json::Value {
        json!({
            "id": id,
            "pid": pid,
            "cwd": "/tmp/project",
            "command": "cargo test",
            "exit": exit,
            "signal": signal,
            "startedAt": started_at,
            "endedAt": ended_at,
            "output": "ok",
        })
    }

    #[test]
    fn process_item_projects_a_running_process() {
        let mut p = proc("p1", 42, 1_766_000_000_000);
        let item = process_item(&p);
        assert_eq!(item.uid, "process:42:1766000000000");
        assert_eq!(item.id, "p1");
        assert_eq!(item.kind, BgKind::Process);
        assert_eq!(item.title, "cargo test");
        assert_eq!(item.cwd, "/tmp/project");
        assert_eq!(item.status, BgStatus::Running);
        assert_eq!(item.started_at, iso_ms(1_766_000_000_000));
        assert_eq!(item.started_at, "2025-12-17T19:33:20.000Z");
        assert_eq!(item.ended_at, None);
        assert_eq!(item.pid, Some(42));
        assert_eq!(item.session_id, None);
        assert_eq!(item.worktree, None);
        assert_eq!(
            item.log_file,
            Some(crate::bgresults::file_for("/tmp/project").to_string_lossy().into_owned())
        );
        assert!(!item.unread);
        assert_eq!(item.on_complete, OnComplete::Continue);

        // A done row without a status set is not running.
        p.done = true;
        assert_eq!(process_item(&p).status, BgStatus::Failed);
    }

    /// The item's completion policy is the process's own: a `notify` process projects as
    /// `OnComplete::Notify` and its frame does not claim a pending reconciliation; the default
    /// `continue` still does.
    #[test]
    fn process_item_carries_the_process_completion_policy_into_the_frame() {
        let mut p = proc("p1", 42, 1000);
        p.done = true;
        p.exit_code = Some(0);
        p.on_complete = "notify".into();
        assert_eq!(process_item(&p).on_complete, OnComplete::Notify);
        let finished = finished_process_item(&p);
        assert_eq!(finished.on_complete, OnComplete::Notify);
        assert_eq!(
            background_frame("finished", &finished)["pendingReconcile"],
            json!(false),
            "a notify process owes the model channel nothing"
        );

        p.on_complete = "continue".into();
        assert_eq!(process_item(&p).on_complete, OnComplete::Continue);
        assert_eq!(
            background_frame("finished", &process_item(&p))["pendingReconcile"],
            json!(true)
        );
    }

    #[test]
    fn finished_process_status_maps_exit_and_signal() {
        let mut p = proc("p1", 42, 1000);
        p.done = true;
        p.exit_code = Some(0);
        assert_eq!(process_item(&p).status, BgStatus::Done);
        assert_eq!(process_item(&p).ended_at, None);

        p.exit_code = Some(2);
        assert_eq!(process_item(&p).status, BgStatus::Failed);

        // Killed by a signal: Stopped, even if no exit code was left behind.
        p.exit_code = None;
        p.signal = Some("SIGTERM".into());
        assert_eq!(process_item(&p).status, BgStatus::Stopped);
    }

    #[test]
    fn finished_process_item_carries_the_end_time() {
        let mut p = proc("p1", 42, 1000);
        // A live started row has no end time yet.
        assert_eq!(process_item(&p).ended_at, None);

        p.done = true;
        p.exit_code = Some(0);
        let done = finished_process_item(&p);
        assert_eq!(done.status, BgStatus::Done);
        let ended = done.ended_at.as_deref().expect("finished item carries endedAt");
        assert!(ended.ends_with('Z') && ended.len() == 24, "ISO ms timestamp: {ended}");
        assert!(ended > done.started_at.as_str());

        p.exit_code = Some(2);
        let failed = finished_process_item(&p);
        assert_eq!(failed.status, BgStatus::Failed);
        assert!(failed.ended_at.is_some());

        // Killed by a signal: Stopped, with the end time still filled in.
        p.exit_code = None;
        p.signal = Some("SIGTERM".into());
        let stopped = finished_process_item(&p);
        assert_eq!(stopped.status, BgStatus::Stopped);
        assert!(stopped.ended_at.is_some());
    }

    #[test]
    fn result_item_projects_a_history_line() {
        let line = result_line("p3", 7, 1_766_000_000_000, Some(0), None, 1_766_000_005_000);
        let item = result_item(&line);
        assert_eq!(item.uid, "process:7:1766000000000");
        assert_eq!(item.id, "p3");
        assert_eq!(item.kind, BgKind::Process);
        assert_eq!(item.title, "cargo test");
        assert_eq!(item.cwd, "/tmp/project");
        assert_eq!(item.status, BgStatus::Done);
        assert_eq!(item.started_at, "2025-12-17T19:33:20.000Z");
        assert_eq!(item.ended_at, Some(iso_ms(1_766_000_005_000)));
        assert_eq!(item.pid, Some(7));
        assert_eq!(item.session_id, None);
        assert_eq!(item.worktree, None);
        assert_eq!(
            item.log_file,
            Some(crate::bgresults::file_for("/tmp/project").to_string_lossy().into_owned())
        );
        assert!(!item.unread);
        assert_eq!(item.on_complete, OnComplete::Continue);

        let failed = result_item(&result_line("p4", 8, 1000, Some(1), None, 2000));
        assert_eq!(failed.status, BgStatus::Failed);
        let stopped = result_item(&result_line("p5", 9, 1000, None, Some("SIGKILL"), 2000));
        assert_eq!(stopped.status, BgStatus::Stopped);
        let no_end = result_item(&json!({"id": "p6", "pid": 10, "cwd": "/w", "command": "x", "exit": 0, "startedAt": 1000}));
        assert_eq!(no_end.ended_at, None);
        assert_eq!(no_end.status, BgStatus::Done);
    }

    #[test]
    fn result_item_falls_back_to_unknown_for_lines_without_identity() {
        // An empty object: no panic, Unknown, the zero fallback uid, empty strings and no pid.
        let empty = result_item(&json!({}));
        assert_eq!(empty.uid, "process-result::0");
        assert_eq!(empty.id, "");
        assert_eq!(empty.kind, BgKind::Process);
        assert_eq!(empty.status, BgStatus::Unknown);
        assert_eq!(empty.title, "");
        assert_eq!(empty.cwd, "");
        assert_eq!(empty.started_at, "");
        assert_eq!(empty.ended_at, None);
        assert_eq!(empty.pid, None);
        assert_eq!(
            empty.log_file,
            Some(crate::bgresults::file_for("").to_string_lossy().into_owned())
        );

        // An id but no pid or start time: the fallback uid names the id and the missing end (0).
        let id_only = result_item(&json!({"id": "p7"}));
        assert_eq!(id_only.uid, "process-result:p7:0");
        assert_eq!(id_only.status, BgStatus::Unknown);
        assert_eq!(id_only.pid, None);
        assert_eq!(id_only.ended_at, None);

        // Wrong-typed fields are ignored, not panicked on: no pid, so no stable identity.
        let wrong_types = result_item(&json!({"id": "p7", "pid": "oops", "startedAt": "1000"}));
        assert_eq!(wrong_types.uid, "process-result:p7:0");
        assert_eq!(wrong_types.status, BgStatus::Unknown);
        assert_eq!(wrong_types.pid, None);
        assert_eq!(wrong_types.started_at, "");

        // A pid beyond u32 does not fit, so it is treated as missing identity too.
        let overflow = result_item(&json!({"pid": 4294967296u64, "startedAt": 1, "exit": 0}));
        assert_eq!(overflow.uid, "process-result::0");
        assert_eq!(overflow.status, BgStatus::Unknown);
        assert_eq!(overflow.pid, None);

        // A string exit is not an exit code: the line cannot establish a final status.
        let string_exit = result_item(&json!({"id": "p7", "pid": 1, "startedAt": 1, "exit": "0"}));
        assert_eq!(string_exit.uid, "process:1:1");
        assert_eq!(string_exit.status, BgStatus::Unknown);
        assert_eq!(string_exit.ended_at, None);
    }

    #[test]
    fn result_item_computes_status_and_treats_an_empty_signal_as_none() {
        // Status is derived from exit/signal: a `status` key on the line is ignored, and a line
        // that only carries `"status"` has no exit or signal, so it is Unknown.
        let claimed = result_item(&json!({"id": "p1", "pid": 1, "startedAt": 1, "status": "running"}));
        assert_eq!(claimed.status, BgStatus::Unknown);
        let claimed_done = result_item(&json!({"id": "p1", "pid": 1, "startedAt": 1, "status": "done", "exit": 3}));
        assert_eq!(claimed_done.status, BgStatus::Failed);

        // An empty signal string (what serde writes for `Option<String>::None`) is no signal in
        // `process_status`: it never yields Stopped, so exit decides between Done and Failed.
        let empty_signal_done = result_item(&json!({"id": "p1", "pid": 1, "startedAt": 1, "exit": 0, "signal": ""}));
        assert_eq!(empty_signal_done.status, BgStatus::Done);
        let empty_signal_failed = result_item(&json!({"id": "p1", "pid": 1, "startedAt": 1, "exit": 1, "signal": ""}));
        assert_eq!(empty_signal_failed.status, BgStatus::Failed);
        // With no exit, the presence of a `signal` key (even empty) is what keeps the line out of
        // the Unknown branch of `result_item`; the empty string is then "no signal", so there is
        // no exit 0 to make it Done and it falls through to Failed. (Empty signal never yields
        // Stopped; `process_status` only returns Stopped for a non-empty signal.)
        let empty_signal_no_exit = result_item(&json!({"id": "p1", "pid": 1, "startedAt": 1, "signal": ""}));
        assert_eq!(empty_signal_no_exit.status, BgStatus::Failed);
        // Contrast: no `signal` key at all and no exit is Unknown (the guard in result_item).
        let no_exit_no_signal = result_item(&json!({"id": "p1", "pid": 1, "startedAt": 1}));
        assert_eq!(no_exit_no_signal.status, BgStatus::Unknown);
        // A non-empty signal wins over exit 0.
        let real_signal = result_item(&json!({"id": "p1", "pid": 1, "startedAt": 1, "exit": 0, "signal": "SIGINT"}));
        assert_eq!(real_signal.status, BgStatus::Stopped);
    }

    #[test]
    fn process_and_its_result_collapse_to_one_item_with_ended_at() {
        let mut p = proc("p1", 42, 1_766_000_000_000);
        p.done = true;
        p.exit_code = Some(0);
        let live = vec![process_item(&p)];
        let results = vec![result_line("p1", 42, 1_766_000_000_000, Some(0), None, 1_766_000_005_000)];

        let merged = merge_process_history(live, results);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].uid, "process:42:1766000000000");
        assert_eq!(merged[0].status, BgStatus::Done);
        assert_eq!(merged[0].ended_at, Some(iso_ms(1_766_000_005_000)));
        assert!(!merged[0].unread);
        assert_eq!(merged[0].on_complete, OnComplete::Continue);
    }

    #[test]
    fn merge_fills_end_time_and_signal_status_for_a_live_row() {
        // The live row still says running, but history recorded a SIGTERM: status and end time
        // both come from the history line.
        let live = vec![process_item(&proc("p1", 42, 1000))];
        let results = vec![result_line("p1", 42, 1000, None, Some("SIGTERM"), 5000)];
        let merged = merge_process_history(live, results);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].status, BgStatus::Stopped);
        assert_eq!(merged[0].ended_at, Some(iso_ms(5000)));
    }

    #[test]
    fn merge_keeps_a_live_running_row_running_when_history_has_no_final_status() {
        // A history line with neither exit nor signal cannot establish how the process ended,
        // so it projects as Unknown, and that Unknown must not overwrite the live Running
        // status. The end time it carries is still applied.
        let live = vec![process_item(&proc("p1", 42, 1000))];
        let results = vec![json!({"id": "p1", "pid": 42, "cwd": "/tmp/project", "startedAt": 1000, "endedAt": 5000})];
        let projected = result_item(&results[0]);
        assert_eq!(projected.uid, "process:42:1000");
        assert_eq!(projected.status, BgStatus::Unknown);
        assert_eq!(projected.ended_at, Some(iso_ms(5000)));

        let merged = merge_process_history(live, results);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].uid, "process:42:1000");
        assert_eq!(merged[0].status, BgStatus::Running);
        assert_eq!(merged[0].ended_at, Some(iso_ms(5000)));
    }

    #[test]
    fn merge_places_orphan_history_lines_after_live_items_and_collapses_identical_ones() {
        let live = vec![
            process_item(&proc("p1", 42, 1000)),
            process_item(&proc("p2", 43, 1500)),
        ];
        // An orphan (no live row, and no pid/startedAt so only the fallback uid identifies it)
        // alongside a live item's own history line. The orphan is listed the same way twice.
        let orphan = json!({"id": "p7", "command": "make deploy", "cwd": "/srv/app", "exit": 1, "endedAt": 3000});
        let results = vec![
            orphan.clone(),
            result_line("p1", 42, 1000, Some(0), None, 2000),
            orphan,
        ];
        let merged = merge_process_history(live, results);
        let uids: Vec<&str> = merged.iter().map(|i| i.uid.as_str()).collect();
        assert_eq!(
            uids,
            vec!["process:42:1000", "process:43:1500", "process-result:p7:3000"]
        );
        assert_eq!(merged[0].status, BgStatus::Done);
        assert_eq!(merged[0].ended_at, Some(iso_ms(2000)));
        // The live item with no history is untouched.
        assert_eq!(merged[1].status, BgStatus::Running);
        assert_eq!(merged[1].ended_at, None);
        // The orphan: one item, Unknown, appended after every live item.
        assert_eq!(merged[2].id, "p7");
        assert_eq!(merged[2].kind, BgKind::Process);
        assert_eq!(merged[2].title, "make deploy");
        assert_eq!(merged[2].cwd, "/srv/app");
        assert_eq!(merged[2].status, BgStatus::Unknown);
        assert_eq!(merged[2].started_at, "");
        assert_eq!(merged[2].ended_at, Some(iso_ms(3000)));
        assert_eq!(merged[2].pid, None);
        assert!(!merged[2].unread);
    }

    #[test]
    fn result_only_line_becomes_an_item_and_duplicates_collapse() {
        let live = vec![process_item(&proc("p1", 42, 1000))];
        let results = vec![
            result_line("p1", 42, 1000, Some(0), None, 2000),
            // Same process written twice (e.g. re-recorded): one item.
            result_line("p1", 42, 1000, Some(0), None, 2000),
            result_line("p2", 43, 3000, Some(3), None, 4000),
            result_line("p2", 43, 3000, Some(3), None, 4000),
            // Same pid, different start time: a different process, not a duplicate.
            result_line("p9", 42, 9000, Some(0), None, 9500),
        ];
        let merged = merge_process_history(live, results);
        let uids: Vec<&str> = merged.iter().map(|i| i.uid.as_str()).collect();
        assert_eq!(
            uids,
            vec!["process:42:1000", "process:43:3000", "process:42:9000"]
        );
        assert_eq!(merged[0].ended_at, Some(iso_ms(2000)));
        assert_eq!(merged[1].id, "p2");
        assert_eq!(merged[1].status, BgStatus::Failed);
        assert_eq!(merged[1].ended_at, Some(iso_ms(4000)));
        assert_eq!(merged[2].id, "p9");
        assert_eq!(merged[2].status, BgStatus::Done);

        // A live-only running process with no history stays as it is.
        let merged = merge_process_history(vec![process_item(&proc("p1", 44, 1000))], vec![]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].status, BgStatus::Running);
    }

    fn registry_task(extra: Value) -> Value {
        let mut t = json!({
            "id": "bg-abc123",
            "name": "task: inspect",
            "prompt": "look at the parser and report the bug",
            "worktree": "/tmp/wt/bg-abc123",
            "pid": 4242,
            "logFile": "/tmp/tango/bg-logs/bg-abc123.jsonl",
            "status": "running",
            "startedAt": "2026-12-18T10:00:00.000Z",
            "command": "tango serve --cwd /tmp/wt/bg-abc123"
        });
        for (k, v) in extra.as_object().unwrap() {
            t[k] = v.clone();
        }
        t
    }

    /// A registry row without `parent` is the `bg` tool's background prompt; with `parent` it is
    /// a registered sub-agent. Both report completion to the model channel.
    #[test]
    fn registry_row_projects_kind_by_parent_and_always_notifies() {
        let bg = registry_item(&registry_task(json!({})));
        assert_eq!(bg.uid, "task:bg-abc123");
        assert_eq!(bg.kind, BgKind::Bg);
        assert_eq!(bg.id, "bg-abc123");
        assert_eq!(bg.title, "look at the parser and report the bug");
        assert_eq!(bg.cwd, "/tmp/wt/bg-abc123");
        assert_eq!(bg.status, BgStatus::Running);
        assert_eq!(bg.started_at, "2026-12-18T10:00:00.000Z");
        assert_eq!(bg.ended_at, None);
        assert_eq!(bg.pid, Some(4242));
        assert_eq!(bg.session_id, None);
        assert_eq!(bg.worktree.as_deref(), Some("/tmp/wt/bg-abc123"));
        assert_eq!(bg.log_file.as_deref(), Some("/tmp/tango/bg-logs/bg-abc123.jsonl"));
        assert!(!bg.unread);
        assert_eq!(bg.on_complete, OnComplete::Notify);

        // An explicit null `parent` is absent: still `Bg`.
        let null_parent = registry_item(&registry_task(json!({"parent": null})));
        assert_eq!(null_parent.kind, BgKind::Bg);

        let sub = registry_item(&registry_task(json!({"parent": "sess-parent-1"})));
        assert_eq!(sub.uid, "task:bg-abc123");
        assert_eq!(sub.kind, BgKind::Subagent);
        assert_eq!(sub.on_complete, OnComplete::Notify);
    }

    /// Registry status strings map onto the model; an unrecognized or missing one is `Unknown`,
    /// never treated as running. Title falls back to `name`, cwd to `cwd`, pid below 0 is none.
    #[test]
    fn registry_row_maps_status_and_fallbacks() {
        let cases = [
            ("running", BgStatus::Running),
            ("done", BgStatus::Done),
            ("failed", BgStatus::Failed),
            ("stopped", BgStatus::Stopped),
            ("mystery", BgStatus::Unknown),
        ];
        for (raw, want) in cases {
            let item = registry_item(&registry_task(json!({"status": raw})));
            assert_eq!(item.status, want, "status {raw}");
        }
        let missing = registry_task(json!({}));
        let mut t = missing.clone();
        t.as_object_mut().unwrap().remove("status");
        assert_eq!(registry_item(&t).status, BgStatus::Unknown);

        let mut t = missing.clone();
        t.as_object_mut().unwrap().remove("prompt");
        t["name"] = json!("named task");
        assert_eq!(registry_item(&t).title, "named task");

        let mut t = missing.clone();
        t.as_object_mut().unwrap().remove("worktree");
        t["cwd"] = json!("/srv/project");
        let item = registry_item(&t);
        assert_eq!(item.cwd, "/srv/project");
        assert_eq!(item.worktree, None);

        let mut t = missing.clone();
        t.as_object_mut().unwrap().remove("worktree");
        assert_eq!(registry_item(&t).cwd, "");

        let mut t = missing.clone();
        t["pid"] = json!(-1);
        assert_eq!(registry_item(&t).pid, None);
        t["pid"] = json!(7);
        assert_eq!(registry_item(&t).pid, Some(7));

        let mut t = missing.clone();
        t["endedAt"] = json!("2026-12-18T10:05:00.000Z");
        t["sessionId"] = json!("sess-child-1");
        let item = registry_item(&t);
        assert_eq!(item.ended_at.as_deref(), Some("2026-12-18T10:05:00.000Z"));
        assert_eq!(item.session_id.as_deref(), Some("sess-child-1"));
    }

    /// A persisted worker session is history: its identity is the parent plus its own session id,
    /// its status is `Unknown` (a session file never proves the worker is running), and its log
    /// is the session's own transcript under the sessions directory.
    #[test]
    fn worker_session_projects_history_item() {
        let meta = json!({
            "kind": "meta",
            "id": "a1b2c3d4-worker",
            "name": "task: inspect",
            "cwd": "/srv/project",
            "createdAt": "2026-12-18T11:00:00.000Z",
            "parent": "sess-parent-9",
            "branch": "tango/bg"
        });
        let item = worker_session_item(&meta);
        assert_eq!(item.uid, "worker:sess-parent-9:a1b2c3d4-worker");
        assert_eq!(item.kind, BgKind::Task);
        assert_eq!(item.id, "a1b2c3d4-worker");
        assert_eq!(item.title, "task: inspect");
        assert_eq!(item.cwd, "/srv/project");
        assert_eq!(item.status, BgStatus::Unknown);
        assert_eq!(item.started_at, "2026-12-18T11:00:00.000Z");
        assert_eq!(item.ended_at, None);
        assert_eq!(item.pid, None);
        assert_eq!(item.session_id.as_deref(), Some("a1b2c3d4-worker"));
        assert_eq!(item.worktree, None);
        let want_log = crate::paths::sessions_dir().join("a1b2c3d4-worker.jsonl");
        assert_eq!(item.log_file.as_deref(), Some(want_log.to_string_lossy().as_ref()));
        assert!(!item.unread);
        assert_eq!(item.on_complete, OnComplete::Notify);
    }

    /// A live worker replaces its persisted session row (matched by session id, whatever parent
    /// uid the live item carries) and keeps its place in the live order; history-only rows follow.
    #[test]
    fn merge_workers_live_overrides_history_by_session_id() {
        let hist_old = worker_session_item(&json!({
            "id": "w-old", "name": "task: old", "cwd": "/p", "createdAt": "t0", "parent": "p"
        }));
        let hist_live = worker_session_item(&json!({
            "id": "w-live", "name": "task: live", "cwd": "/p", "createdAt": "t1", "parent": "p"
        }));
        let hist_dup = worker_session_item(&json!({
            "id": "w-live", "name": "task: live", "cwd": "/p", "createdAt": "t1", "parent": "p"
        }));
        let mut live = worker_session_item(&json!({
            "id": "w-live", "name": "task: live", "cwd": "/p", "createdAt": "t1", "parent": "p"
        }));
        live.uid = "worker:other-parent:w-live".into();
        live.status = BgStatus::Running;
        live.title = "task: live (running)".into();
        let mut live_only = live.clone();
        live_only.session_id = Some("w-fresh".into());
        live_only.id = "w-fresh".into();
        live_only.uid = "worker:p:w-fresh".into();

        let live_map: BTreeMap<String, BgWorkItem> = [(live.uid.clone(), live.clone())]
            .into_iter()
            .chain([(live_only.uid.clone(), live_only.clone())])
            .collect();
        let merged = merge_workers(&live_map, vec![hist_old.clone(), hist_live, hist_dup]);

        let uids: Vec<&str> = merged.iter().map(|i| i.uid.as_str()).collect();
        assert_eq!(uids, vec!["worker:other-parent:w-live", "worker:p:w-fresh", hist_old.uid.as_str()]);
        assert_eq!(merged[0], live);
        assert_eq!(merged[1], live_only);

        // With no live workers, history passes through untouched.
        let merged = merge_workers(&BTreeMap::new(), vec![hist_old.clone()]);
        assert_eq!(merged, vec![hist_old]);
    }

    #[test]
    fn clear_unread_persists_and_rolls_back_on_save_failure() {
        let root = temp_root("markread");
        let a = "process:42:1000";
        let b = "process:7:2000";
        let mut co = Coordination::load(&root);
        co.set_unread(a, true);
        co.set_unread(b, true);
        co.save().unwrap();
        assert_eq!(co.unread_uids(), vec![a.to_string(), b.to_string()]);

        co.clear_unread(&[a.to_string()]).unwrap();
        assert!(!co.is_unread(a));
        assert!(co.is_unread(b));
        assert_eq!(co.unread_uids(), vec![b.to_string()]);
        let reloaded = Coordination::load(&root);
        assert!(!reloaded.is_unread(a));
        assert!(reloaded.is_unread(b));

        // A pending change to another uid, made before the failing clear, must survive the
        // failure and flush on the next successful save.
        let c = "process:9:3000";
        co.set_unread(c, true);
        co.set_policy(c, Some(OnComplete::Notify));

        // A save that fails (the state path is a directory, so reading it fails) leaves the
        // in-memory state as it was: the marker and its pending dirty bit stay.
        let state_path = root.join("background-state.json");
        std::fs::remove_file(&state_path).unwrap();
        std::fs::create_dir(&state_path).unwrap();
        let err = co.clear_unread(&[b.to_string()]).unwrap_err();
        assert!(!err.to_string().is_empty());
        assert!(
            co.is_unread(b),
            "a failed clear must keep the unread marker in memory: {err}"
        );
        assert_eq!(co.unread_uids(), vec![b.to_string(), c.to_string()]);
        assert!(co.is_unread(c));
        assert_eq!(co.policy(c), Some(OnComplete::Notify));

        // Removing the obstacle and saving again must not flush the failed clear: the cleared
        // uid is still unread on disk, and the other uid's pending changes are persisted with it.
        std::fs::remove_dir_all(&state_path).unwrap();
        co.save().unwrap();
        let reloaded = Coordination::load(&root);
        assert!(
            reloaded.is_unread(b),
            "a later save must not flush the failed clear"
        );
        assert!(
            reloaded.is_unread(c),
            "the other uid's pending unread marker flushes on that save"
        );
        assert_eq!(
            reloaded.policy(c),
            Some(OnComplete::Notify),
            "the other uid's pending policy flushes on that save"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
