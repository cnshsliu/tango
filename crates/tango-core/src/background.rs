//! The Background Center's shared vocabulary: one item model for every kind of background work,
//! plus the small durable coordination file (unread marks, handled receipts, completion policy).
//!
//! This module only models items and coordination state. Existing authorities — `processes`,
//! `bgtask`, the `task` runner, `bgresults` — remain the source of truth for execution.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

const STATE_FILE: &str = "background-state.json";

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
}

fn default_version() -> u32 {
    1
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct State {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    items: BTreeMap<String, Entry>,
}

impl Default for State {
    fn default() -> Self {
        State {
            version: default_version(),
            items: BTreeMap::new(),
        }
    }
}

/// Per-uid coordination state persisted at `<root>/background-state.json`: unread marker,
/// handled receipt timestamp, and explicit completion policy. A missing or corrupt file loads as
/// empty coordination.
pub struct Coordination {
    root: PathBuf,
    state: State,
}

impl Coordination {
    /// Load coordination from `<root>/background-state.json`. Missing or corrupt files recover to
    /// empty coordination.
    pub fn load(root: &Path) -> Coordination {
        let path = root.join(STATE_FILE);
        let state = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<State>(&s).ok())
            .unwrap_or_default();
        Coordination {
            root: root.to_path_buf(),
            state,
        }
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

    pub fn set_unread(&mut self, uid: &str, unread: bool) {
        let entry = self.state.items.entry(uid.to_string()).or_default();
        entry.unread = unread;
        self.prune(uid);
    }

    pub fn set_policy(&mut self, uid: &str, policy: impl Into<Option<OnComplete>>) {
        let entry = self.state.items.entry(uid.to_string()).or_default();
        entry.policy = policy.into();
        self.prune(uid);
    }

    /// Record that the completion for `uid` was handled at `at`, and persist the change.
    pub fn mark_handled(&mut self, uid: &str, at: impl Into<String>) -> io::Result<()> {
        let entry = self.state.items.entry(uid.to_string()).or_default();
        entry.handled_at = Some(at.into());
        self.save()
    }

    /// Atomically write the coordination file (tmp + rename).
    pub fn save(&self) -> io::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        let nonce: u64 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let path = self.root.join(STATE_FILE);
        let tmp = PathBuf::from(format!(
            "{}.{}.{:x}.tmp",
            path.to_string_lossy(),
            std::process::id(),
            nonce
        ));
        let text = serde_json::to_string_pretty(&self.state)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        std::fs::write(&tmp, text + "\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        if let Err(e) = crate::fs_retry::rename_retry(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }

    /// Drop an entry that carries no state, so cleared uids do not accumulate.
    fn prune(&mut self, uid: &str) {
        if let Some(e) = self.state.items.get(uid) {
            if !e.unread && e.handled_at.is_none() && e.policy.is_none() {
                self.state.items.remove(uid);
            }
        }
    }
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

        // Only the final state file remains: the atomic write leaves no tmp file behind.
        let names: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["background-state.json".to_string()]);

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
}
