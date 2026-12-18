//! The Background Center's shared vocabulary: one item model for every kind of background work,
//! plus the small durable coordination file (unread marks, handled receipts, completion policy).
//!
//! This module only models items and coordination state. Existing authorities — `processes`,
//! `bgtask`, the `task` runner, `bgresults` — remain the source of truth for execution.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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
    /// The protocol JSON shape emitted in serve frames and returned by `background_list`/`show`.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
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
fn write_atomic_private(root: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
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
    use serde_json::json;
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
}
