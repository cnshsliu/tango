//! The Background Center read API: one list for every kind of background work a serve owns —
//! shell background processes (live book + persisted `bgresults` history), the `bg`/`subagent`
//! task registry, persisted `task` worker sessions, and the live worker book — plus show (with a
//! bounded, redacted log tail), stop and mark-read.
//!
//! Assembly is pure: [`assemble`] takes the sources already read and returns one [`BgWorkItem`]
//! per uid. The `Serve` methods hand it the real books; coordination (unread marks, completion
//! policy) is applied on top and a read never persists it.
use super::*;
use crate::background::{
    merge_process_history, process_item, registry_item, worker_session_item, BgKind, BgStatus,
    BgWorkItem, Coordination,
};
use crate::agent::Shared;
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};

/// Lines of a log file `background_show` returns at most (the tail).
pub const LOG_TAIL_LINES: usize = 40;
/// Bytes `background_show` reads from the end of a log file at most: a log is never read whole.
pub const LOG_TAIL_BYTES: u64 = 64 * 1024;

/// The Background Center's two sources the serve owns: durable coordination (unread marks,
/// completion policy, receipts) and the live `task` worker book shared with the task runner.
pub struct BackgroundCenter {
    pub coordination: Mutex<Coordination>,
    pub workers: Shared<BTreeMap<String, BgWorkItem>>,
}

impl BackgroundCenter {
    pub fn new(workers: Shared<BTreeMap<String, BgWorkItem>>) -> BackgroundCenter {
        BackgroundCenter {
            coordination: Mutex::new(Coordination::load(&crate::paths::tango_dir())),
            workers,
        }
    }
}

/// The sources one Background Center read assembles from, already read.
pub struct Sources {
    pub live: Vec<crate::processes::BgProcess>,
    pub results: Vec<Value>,
    pub registry: Vec<Value>,
    pub sessions: Vec<Value>,
    pub live_workers: BTreeMap<String, BgWorkItem>,
}

/// One item per uid:
/// - live shell processes merged with `bgresults` history (`background::merge_process_history`);
/// - task-registry rows (`registry_item`), `bg` and `subagent`;
/// - persisted `task` worker sessions (`worker_session_item`), filtered to `parent` a string
///   and a `task:` name, here with status `Unknown` (history is not evidence of a live worker);
/// - the live worker book, overriding by uid (a live worker replaces its own history row, and a
///   history row that mapped to a live worker's uid is dropped).
pub fn assemble(src: &Sources) -> Vec<BgWorkItem> {
    let live: Vec<BgWorkItem> = src.live.iter().map(process_item).collect();
    let mut items = merge_process_history(live, src.results.clone());
    let mut seen: std::collections::BTreeSet<String> = items.iter().map(|i| i.uid.clone()).collect();
    for row in &src.registry {
        let item = registry_item(row);
        if seen.insert(item.uid.clone()) {
            items.push(item);
        }
    }
    let live_session_ids: std::collections::BTreeSet<&str> = src
        .live_workers
        .values()
        .filter_map(|w| w.session_id.as_deref())
        .collect();
    for row in &src.sessions {
        let is_worker = row.get("parent").is_some_and(|p| p.is_string())
            && row
                .get("name")
                .and_then(|n| n.as_str())
                .is_some_and(|n| n.starts_with("task:"));
        if !is_worker {
            continue;
        }
        let item = worker_session_item(row);
        if item.session_id.as_deref().is_some_and(|s| live_session_ids.contains(s)) {
            continue;
        }
        if seen.insert(item.uid.clone()) {
            items.push(item);
        }
    }
    for (uid, live) in &src.live_workers {
        if let Some(slot) = items.iter_mut().find(|i| &i.uid == uid) {
            *slot = live.clone();
        } else {
            items.push(live.clone());
        }
    }
    items
}

/// Is an item's `cwd` the serve's `cwd`? Text first, then both resolved through symlinks
/// (`/tmp` and `/private/tmp` are the same directory).
pub fn same_cwd(item_cwd: &str, cwd: &str) -> bool {
    SessionStore::same_dir(item_cwd, std::path::Path::new(cwd))
}

/// Apply coordination to an item.
fn coordinate(mut item: BgWorkItem, co: &Coordination) -> BgWorkItem {
    item.unread = co.is_unread(&item.uid);
    if let Some(p) = co.policy(&item.uid) {
        item.on_complete = p;
    }
    item
}

/// The list reply: coordinated items relevant to `cwd` (Running always; a finished item when
/// `all_dirs` or it belongs to `cwd`), sorted by `started_at` descending, plus counts.
fn finish_list(mut items: Vec<BgWorkItem>, cwd: &str, all_dirs: bool, co: &Coordination) -> Value {
    items.retain(|i| i.status == BgStatus::Running || all_dirs || same_cwd(&i.cwd, cwd));
    let mut kept: Vec<BgWorkItem> = items.into_iter().map(|i| coordinate(i, co)).collect();
    kept.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    let running = kept.iter().filter(|i| i.status == BgStatus::Running).count();
    let unread = kept.iter().filter(|i| i.unread).count();
    json!({
        "items": kept.iter().map(|i| i.to_json()).collect::<Vec<_>>(),
        "running": running,
        "unread": unread,
    })
}

/// The tail of a log file: at most the last [`LOG_TAIL_BYTES`] are read (never the whole file),
/// then the last [`LOG_TAIL_LINES`] non-empty lines, secrets redacted. `None` when the path is
/// not a readable regular file.
pub fn log_tail(path: &str) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let start = meta.len().saturating_sub(LOG_TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.take(LOG_TAIL_BYTES).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    // A window that starts mid-file starts mid-line: that line is incomplete, drop it.
    let text = if start > 0 {
        text.split_once('\n').map(|(_, rest)| rest).unwrap_or("")
    } else {
        &text
    };
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail: Vec<&str> = lines[lines.len().saturating_sub(LOG_TAIL_LINES)..].to_vec();
    let secrets = crate::redact::known_secrets();
    Some(crate::redact::redact_text(&tail.join("\n"), &secrets))
}

/// Every `bgresults` line of every directory (`allDirs: true`): each file under
/// `<tango home>/bg-results` plus this directory's own, deduplicated, oldest `endedAt` first.
fn all_results(cwd: &str) -> Vec<Value> {
    let root = crate::paths::tango_dir();
    let dir = root.join("bg-results");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    files.sort();
    if !files.contains(&crate::bgresults::file_under(&root, cwd)) {
        files.push(crate::bgresults::file_under(&root, cwd));
    }
    let mut lines: Vec<Value> = Vec::new();
    for f in files {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        for l in text.lines() {
            if let Ok(v) = serde_json::from_str::<Value>(l) {
                lines.push(v);
            }
        }
    }
    lines.sort_by_key(|l| l["endedAt"].as_u64().unwrap_or(0));
    let key = |l: &Value| {
        (
            l["pid"].as_u64().unwrap_or(0),
            l["startedAt"].as_u64().unwrap_or(0),
            l["id"].as_str().unwrap_or("").to_string(),
            l["endedAt"].as_u64().unwrap_or(0),
        )
    };
    let mut seen = std::collections::BTreeSet::new();
    lines.retain(|l| seen.insert(key(l)));
    lines
}

impl Serve {
    /// The sources, read now: the live process book, `bgresults` history (this directory, or
    /// every directory with `all_dirs`), the task registry (reconciled first, so a dead running
    /// task is already its final state), the persisted sessions and the live worker book.
    fn background_sources(&self, cwd: &str, all_dirs: bool) -> Sources {
        let live = crate::processes::list_processes();
        let results = if all_dirs {
            all_results(cwd)
        } else {
            crate::bgresults::read(cwd)
        };
        let registry = crate::bgtask::reconcile_tasks().unwrap_or_else(|_| crate::bgtask::read_all());
        let sessions = SessionStore::list(&sessions_dir(), false);
        let live_workers = self
            .background
            .workers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        Sources {
            live,
            results,
            registry,
            sessions,
            live_workers,
        }
    }

    /// Every known item (any directory), coordinated, sorted by `started_at` descending.
    fn coordinated_items(&self, cwd: &str, all_dirs: bool) -> Vec<BgWorkItem> {
        let items = assemble(&self.background_sources(cwd, all_dirs));
        let co = self.background.coordination.lock().unwrap_or_else(|p| p.into_inner());
        let mut out: Vec<BgWorkItem> = items.into_iter().map(|i| coordinate(i, &co)).collect();
        out.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        out
    }

    /// `background_list`: one item per uid, filtered to the directory (Running always shown),
    /// coordinated, sorted by `started_at` descending, with `running` and `unread` counts.
    pub fn background_list(&self, cwd: &str, all_dirs: bool) -> Value {
        let items = assemble(&self.background_sources(cwd, all_dirs));
        let co = self.background.coordination.lock().unwrap_or_else(|p| p.into_inner());
        finish_list(items, cwd, all_dirs, &co)
    }

    /// `background_show`: one item by uid plus its bounded log tail in `log` (always a string:
    /// empty when there is no log). `None` when the uid is not a known item (any directory). A
    /// live process's tail comes from its memory buffer; everything else reads at most
    /// [`LOG_TAIL_BYTES`] of `log_file`.
    pub fn background_show(&self, cwd: &str, uid: &str) -> Option<Value> {
        let item = self.coordinated_items(cwd, true).into_iter().find(|i| i.uid == uid)?;
        let log = match item.pid {
            Some(pid) => match crate::processes::get_process(&item.id).filter(|p| p.pid == pid) {
                Some(p) => {
                    let secrets = crate::redact::known_secrets();
                    crate::redact::redact_text(&crate::processes::tail(&p, LOG_TAIL_LINES), &secrets)
                }
                None => item.log_file.as_deref().and_then(log_tail).unwrap_or_default(),
            },
            None => item.log_file.as_deref().and_then(log_tail).unwrap_or_default(),
        };
        let mut v = item.to_json();
        v["log"] = json!(log);
        Some(v)
    }

    /// `background_mark_read`: clear the unread marker of `uid`, or of every uid currently
    /// unread when `uid` is empty. Saved before returning; a save failure is an error and
    /// changes nothing. Returns the uids marked and how many unread items remain.
    pub fn background_mark_read(&self, cwd: &str, uid: &str) -> Result<Value, String> {
        let items = assemble(&self.background_sources(cwd, true));
        // Lock coordination for the whole read-modify-write: the mutex is never held across
        // other locks, and the save failure path must roll the in-memory state back.
        let mut co = self
            .background
            .coordination
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let targets: Vec<String> = if uid.is_empty() {
            items
                .iter()
                .filter(|i| co.is_unread(&i.uid))
                .map(|i| i.uid.clone())
                .collect()
        } else {
            vec![uid.to_string()]
        };
        for t in &targets {
            co.set_unread(t, false);
        }
        if let Err(e) = co.save() {
            return Err(e.to_string());
        }
        let unread = items.iter().filter(|i| co.is_unread(&i.uid)).count();
        Ok(json!({"marked": targets, "unread": unread}))
    }

    /// `background_stop`: stop one item by uid, resolving its kind from the assembled list.
    /// - `Process`: `processes::stop_process` by display id, only when the live row is still the
    ///   item's own pid and is running — a finished item is a no-op returning its status, and a
    ///   pid reused by another process is never killed;
    /// - `Bg`/`Subagent`: `bgtask::stop_by_id` (exact registry id, `is_our_child` guard);
    /// - `Task` (worker): there is no stop mechanism; returns the current status and a note and
    ///   kills nothing.
    /// An unknown uid is an error.
    pub fn background_stop(&self, cwd: &str, uid: &str) -> Result<Value, String> {
        let item = self
            .coordinated_items(cwd, true)
            .into_iter()
            .find(|i| i.uid == uid)
            .ok_or_else(|| format!("no such background item: {uid}"))?;
        let note: Option<String> = match item.kind {
            BgKind::Process => {
                if item.status == BgStatus::Running {
                    let live = crate::processes::get_process(&item.id)
                        .filter(|p| item.pid == Some(p.pid) && !p.done);
                    if let Some(p) = live {
                        crate::processes::stop_process(&p.id, crate::processes::GRACE_MS);
                    }
                }
                None
            }
            BgKind::Bg | BgKind::Subagent => {
                crate::bgtask::stop_by_id(&item.id)?;
                None
            }
            BgKind::Task => Some(if item.status == BgStatus::Running {
                "task workers have no stop command; the worker keeps running".to_string()
            } else {
                "worker already finished".to_string()
            }),
        };
        let after = self
            .coordinated_items(cwd, true)
            .into_iter()
            .find(|i| i.uid == uid)
            .unwrap_or(item);
        let mut v = after.to_json();
        if let Some(n) = note {
            v["note"] = json!(n);
        }
        Ok(v)
    }
}

/// `background_list` / `background_show` / `background_mark_read` / `background_stop` — the
/// immediate-lane Background Center commands. Returns `true` when `name` is one of them, like
/// every sibling dispatch module.
pub(crate) fn background_cmds(sv: &Serve, cmd: &Value, name: &str) -> bool {
    match name {
        "background_list" => {
            let all_dirs = cmd["allDirs"] == json!(true);
            let cwd = sv.cwd();
            sv.ok(cmd, sv.background_list(&cwd, all_dirs));
        }
        "background_show" => {
            let uid = super::cmds::arg(cmd, "uid");
            if uid.is_empty() {
                sv.fail(cmd, "background_show: uid is required");
                return true;
            }
            let cwd = sv.cwd();
            match sv.background_show(&cwd, &uid) {
                Some(v) => sv.ok(cmd, v),
                None => sv.fail(cmd, format!("no such background item: {uid}")),
            }
        }
        "background_mark_read" => {
            let uid = super::cmds::arg(cmd, "uid");
            let cwd = sv.cwd();
            match sv.background_mark_read(&cwd, &uid) {
                Ok(v) => sv.ok(cmd, v),
                Err(e) => sv.fail(cmd, e),
            }
        }
        "background_stop" => {
            let uid = super::cmds::arg(cmd, "uid");
            if uid.is_empty() {
                sv.fail(cmd, "background_stop: uid is required");
                return true;
            }
            let cwd = sv.cwd();
            match sv.background_stop(&cwd, &uid) {
                Ok(v) => sv.ok(cmd, v),
                Err(e) => sv.fail(cmd, e),
            }
        }
        _ => return false,
    }
    true
}
