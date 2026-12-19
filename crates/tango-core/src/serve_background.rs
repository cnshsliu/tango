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
use std::io::{BufRead, Read, Seek, SeekFrom};

/// Lines of a log file `background_show` returns at most (the tail).
pub const LOG_TAIL_LINES: usize = 40;
/// Bytes `background_show` reads from the end of a log file at most: a log is never read whole.
pub const LOG_TAIL_BYTES: u64 = 64 * 1024;

/// The Background Center's two sources the serve owns: durable coordination (unread marks,
/// completion policy, receipts) and the live `task` worker book shared with the task runner.
pub struct BackgroundCenter {
    pub coordination: Shared<Coordination>,
    pub workers: Shared<BTreeMap<String, BgWorkItem>>,
}

impl BackgroundCenter {
    pub fn new(workers: Shared<BTreeMap<String, BgWorkItem>>) -> BackgroundCenter {
        BackgroundCenter {
            coordination: Arc::new(Mutex::new(Coordination::load(&crate::paths::tango_dir()))),
            workers,
        }
    }

    /// Mark a live finish unread in persisted coordination and save — called when a live
    /// `background` finished frame is emitted, so `background_list`/`background_show` (and a
    /// restart) carry the unread marker: persisted state is the source of truth across a TUI
    /// cache refresh. Best-effort: a listener thread must not panic, and a save failure rolls
    /// the in-memory marker back (`Coordination::mark_unread`).
    pub fn note_finished_unread(&self, uid: &str) {
        let mut co = self.coordination.lock().unwrap_or_else(|p| p.into_inner());
        let _ = co.mark_unread(uid);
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
    let secrets = crate::redact::known_secrets();
    log_tail_redacted(path, &secrets)
}

/// [`log_tail`] with the secrets already collected (so tests need no environment).
fn log_tail_redacted(path: &str, secrets: &[crate::redact::Secret]) -> Option<String> {
    // Stat before opening: opening a FIFO (or a device) blocks until the other end appears,
    // so only a regular file is ever opened. Checked again on the open handle in case the path
    // was replaced in between.
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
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
    Some(crate::redact::redact_text(&tail.join("\n"), secrets))
}

/// The tail of a string, bounded to [`LOG_TAIL_BYTES`]: when truncated, the partial first line
/// of the window is dropped.
fn cap_tail(text: &str) -> std::borrow::Cow<'_, str> {
    let cap = LOG_TAIL_BYTES as usize;
    if text.len() <= cap {
        return std::borrow::Cow::Borrowed(text);
    }
    let window = String::from_utf8_lossy(&text.as_bytes()[text.len() - cap..]);
    match window.split_once('\n') {
        Some((_, rest)) => std::borrow::Cow::Owned(rest.to_string()),
        None => std::borrow::Cow::Borrowed(""),
    }
}

/// The `bgresults` files: every file under `<tango home>/bg-results`, plus `cwd`'s own when
/// given (it may not exist yet in the directory listing).
fn result_files(cwd: Option<&str>) -> Vec<std::path::PathBuf> {
    let root = crate::paths::tango_dir();
    let dir = root.join("bg-results");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    files.sort();
    if let Some(cwd) = cwd {
        let own = crate::bgresults::file_under(&root, cwd);
        if !files.contains(&own) {
            files.push(own);
        }
    }
    files
}

/// Every `bgresults` line of every directory (`allDirs: true`): each file under
/// `<tango home>/bg-results` plus this directory's own, deduplicated, oldest `endedAt` first.
fn all_results(cwd: &str) -> Vec<Value> {
    let mut lines: Vec<Value> = Vec::new();
    for f in result_files(Some(cwd)) {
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

/// One `bgresults` line by the item uid it projects to (newest matching line wins), without
/// loading the whole history of every directory.
fn find_result(uid: &str) -> Option<Value> {
    for f in result_files(None) {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        let mut hit: Option<Value> = None;
        for l in text.lines() {
            if let Ok(v) = serde_json::from_str::<Value>(l) {
                if crate::background::result_item(&v).uid == uid {
                    hit = Some(v);
                }
            }
        }
        if hit.is_some() {
            return hit;
        }
    }
    None
}

/// The meta entry of one session file, read without loading its transcript: the last `meta`
/// entry seen wins (`write_meta` appends, so a rename adds a second meta line), and lines are
/// scanned only until the session proves it holds content (the same bar
/// `SessionStore::list(.., false)` applies before showing a session).
fn session_meta(sid: &str) -> Option<Value> {
    if sid.is_empty()
        || sid == "."
        || sid == ".."
        || !sid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return None;
    }
    let path = crate::paths::sessions_dir().join(format!("{sid}.jsonl"));
    // Stat before opening: opening a FIFO (or a device) blocks until the other end appears,
    // so only a regular file is ever opened. Checked again on the open handle in case the path
    // was replaced in between.
    if !std::fs::metadata(&path).ok()?.is_file() {
        return None;
    }
    let file = std::fs::File::open(&path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut reader = std::io::BufReader::new(file);
    let mut line = String::new();
    let mut meta: Option<Value> = None;
    let mut has_content = false;
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        if let Ok(e) = serde_json::from_str::<Value>(&line) {
            let kind = e["kind"].as_str().unwrap_or("");
            if kind == "meta" {
                meta = Some(e);
            } else if crate::session::session_holds_content(kind) {
                has_content = true;
                break;
            }
        }
        line.clear();
    }
    has_content.then_some(meta).flatten()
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

    /// One item by uid, resolved directly from its authority instead of assembling the whole
    /// catalog (no session-directory scan, no every-directory history read unless the uid is a
    /// shell process). `None` when the uid is not a known item.
    fn item_by_uid(&self, uid: &str) -> Option<BgWorkItem> {
        {
            let live = self.background.workers.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(w) = live.get(uid) {
                return Some(w.clone());
            }
        }
        if let Some(id) = uid.strip_prefix("task:") {
            let registry =
                crate::bgtask::reconcile_tasks().unwrap_or_else(|_| crate::bgtask::read_all());
            let row = registry
                .iter()
                .find(|r| r.get("id").and_then(|v| v.as_str()) == Some(id))?;
            return Some(registry_item(row));
        }
        if let Some(rest) = uid.strip_prefix("worker:") {
            let (parent, sid) = rest.rsplit_once(':')?;
            let mut meta = session_meta(sid)?;
            if meta.get("parent").and_then(|v| v.as_str()) != Some(parent) {
                return None;
            }
            if meta.get("id").and_then(|v| v.as_str()).is_none() {
                meta["id"] = json!(sid);
            }
            let item = worker_session_item(&meta);
            return (item.uid == uid).then_some(item);
        }
        if uid.starts_with("process:") || uid.starts_with("process-result:") {
            let live: Vec<BgWorkItem> = crate::processes::list_processes()
                .iter()
                .filter(|p| crate::background::process_uid(p.pid, p.started_at) == uid)
                .map(process_item)
                .collect();
            let history: Vec<Value> = find_result(uid).into_iter().collect();
            if live.is_empty() && history.is_empty() {
                return None;
            }
            let mut items = merge_process_history(live, history);
            return items.pop();
        }
        None
    }

    /// The item's log, bounded and redacted (always a string): a live shell process's buffered
    /// tail, a finished shell process's own `bgresults` output (never the shared per-directory
    /// history file, which carries every process of that directory; bounded to
    /// [`LOG_TAIL_BYTES`] and [`LOG_TAIL_LINES`] non-empty lines like a log file), or at most
    /// [`LOG_TAIL_BYTES`] of the item's own log file.
    fn item_log(item: &BgWorkItem) -> String {
        if item.kind == BgKind::Process {
            let secrets = crate::redact::known_secrets();
            let live = item.pid.and_then(|pid| {
                crate::processes::get_process(&item.id).filter(|p| {
                    p.pid == pid && crate::background::process_uid(p.pid, p.started_at) == item.uid
                })
            });
            if let Some(p) = live {
                return crate::redact::redact_text(
                    &crate::processes::tail(&p, LOG_TAIL_LINES),
                    &secrets,
                );
            }
            let output = find_result(&item.uid)
                .and_then(|l| l.get("output").and_then(|o| o.as_str()).map(String::from))
                .unwrap_or_default();
            let window = cap_tail(&output);
            let lines: Vec<&str> = window.lines().filter(|l| !l.trim().is_empty()).collect();
            let tail: Vec<&str> = lines[lines.len().saturating_sub(LOG_TAIL_LINES)..].to_vec();
            return crate::redact::redact_text(&tail.join("\n"), &secrets);
        }
        item.log_file.as_deref().and_then(log_tail).unwrap_or_default()
    }

    /// `background_list`: one item per uid, filtered to the directory (Running always shown),
    /// coordinated, sorted by `started_at` descending, with `running` and `unread` counts.
    pub fn background_list(&self, cwd: &str, all_dirs: bool) -> Value {
        let items = assemble(&self.background_sources(cwd, all_dirs));
        let co = self.background.coordination.lock().unwrap_or_else(|p| p.into_inner());
        finish_list(items, cwd, all_dirs, &co)
    }

    /// `background_show`: one item by uid plus its bounded log tail in `log` (always a string:
    /// empty when there is no log). `None` when the uid is not a known item (any directory). The
    /// item is resolved by uid alone, without assembling the whole catalog.
    pub fn background_show(&self, _cwd: &str, uid: &str) -> Option<Value> {
        let item = self.item_by_uid(uid)?;
        let item = {
            let co = self.background.coordination.lock().unwrap_or_else(|p| p.into_inner());
            coordinate(item, &co)
        };
        let log = Self::item_log(&item);
        let mut v = item.to_json();
        v["log"] = json!(log);
        Some(v)
    }

    /// `background_mark_read`: clear the unread marker of `uid`, or of every item currently
    /// unread when `uid` is empty. Saved before returning; a save failure is an error and
    /// changes nothing in memory either. Returns the uids marked and how many unread items
    /// remain.
    pub fn background_mark_read(&self, _cwd: &str, uid: &str) -> Result<Value, String> {
        let targets: Vec<String> = if uid.is_empty() {
            let unread = {
                let co = self.background.coordination.lock().unwrap_or_else(|p| p.into_inner());
                co.unread_uids()
            };
            unread
                .into_iter()
                .filter(|u| self.item_by_uid(u).is_some())
                .collect()
        } else {
            vec![uid.to_string()]
        };
        {
            let mut co = self
                .background
                .coordination
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            co.clear_unread(&targets).map_err(|e| e.to_string())?;
        }
        // Count the unread uids that are still items; only the marked-unread uids are resolved,
        // never the whole catalog.
        let unread = {
            let unread = {
                let co = self.background.coordination.lock().unwrap_or_else(|p| p.into_inner());
                co.unread_uids()
            };
            unread.into_iter().filter(|u| self.item_by_uid(u).is_some()).count()
        };
        Ok(json!({"marked": targets, "unread": unread}))
    }

    /// `background_stop`: stop one item by uid, resolved directly from its authority (not by
    /// assembling the whole catalog).
    /// - `Process`: `processes::stop_process` by display id, only when the live row is still the
    ///   item's own pid and start time and is running — a finished item is a no-op returning its
    ///   status, a reused pid is never killed, and a running item that is no longer in the live
    ///   book returns a note saying nothing was stopped;
    /// - `Bg`/`Subagent`: `bgtask::stop_by_id` (exact registry id, `is_our_child` guard);
    /// - `Task` (worker): there is no stop mechanism; returns the current status and a note and
    ///   kills nothing.
    /// An unknown uid is an error.
    pub fn background_stop(&self, _cwd: &str, uid: &str) -> Result<Value, String> {
        let item = self
            .item_by_uid(uid)
            .ok_or_else(|| format!("no such background item: {uid}"))?;
        let note: Option<String> = match item.kind {
            BgKind::Process => {
                let mut note = None;
                if item.status == BgStatus::Running {
                    let live = crate::processes::get_process(&item.id).filter(|p| {
                        !p.done
                            && item.pid == Some(p.pid)
                            && crate::background::process_uid(p.pid, p.started_at) == item.uid
                    });
                    match live {
                        Some(p) => {
                            crate::processes::stop_process(&p.id, crate::processes::GRACE_MS);
                        }
                        None => {
                            note = Some("process is no longer live; nothing to stop".to_string());
                        }
                    }
                }
                note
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
        let after = self.item_by_uid(uid).unwrap_or(item);
        let after = {
            let co = self.background.coordination.lock().unwrap_or_else(|p| p.into_inner());
            coordinate(after, &co)
        };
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background::OnComplete;
    use serde_json::json;

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "tango-serve-bg-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn item(uid: &str, cwd: &str, status: BgStatus, started: &str) -> BgWorkItem {
        BgWorkItem {
            uid: uid.into(),
            id: uid.into(),
            kind: BgKind::Process,
            title: uid.into(),
            cwd: cwd.into(),
            status,
            started_at: started.into(),
            ended_at: None,
            pid: None,
            session_id: None,
            worktree: None,
            log_file: None,
            unread: false,
            on_complete: OnComplete::Continue,
        }
    }

    /// `background_list`: finished items of another directory are filtered out, Running is
    /// always kept, and unread/policy coordination is applied on top.
    #[test]
    fn finish_list_filters_by_directory_and_applies_coordination() {
        let root = temp_root("finish-list");
        let mut co = Coordination::load(&root);
        co.set_unread("done-here", true);
        co.set_policy("run-here", Some(OnComplete::Notify));
        let items = vec![
            item("done-other", "/other", BgStatus::Done, "2026-12-19T01:00:00.000Z"),
            item("run-other", "/other", BgStatus::Running, "2026-12-19T02:00:00.000Z"),
            item("done-here", "/work", BgStatus::Done, "2026-12-19T03:00:00.000Z"),
            item("run-here", "/work", BgStatus::Running, "2026-12-19T00:00:00.000Z"),
        ];
        let v = finish_list(items.clone(), "/work", false, &co);
        let listed = v["items"].as_array().unwrap();
        let uids: Vec<&str> = listed.iter().map(|i| i["uid"].as_str().unwrap()).collect();
        assert_eq!(
            uids,
            vec!["done-here", "run-other", "run-here"],
            "done items of other directories drop; running stay; newest first"
        );
        assert_eq!(v["running"], json!(2));
        assert_eq!(v["unread"], json!(1));
        let by = |uid: &str| listed.iter().find(|i| i["uid"] == uid).unwrap().clone();
        assert_eq!(by("done-here")["unread"], json!(true));
        assert_eq!(
            by("run-here")["onComplete"],
            json!("notify"),
            "a policy in coordination overrides the item default"
        );

        let all = finish_list(items, "/work", true, &co);
        assert_eq!(all["items"].as_array().unwrap().len(), 4);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn same_cwd_compares_text_and_resolves_symlinks() {
        let root = temp_root("same-cwd");
        let real = root.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = root.join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let r = real.to_string_lossy().into_owned();
        let l = link.to_string_lossy().into_owned();
        assert!(same_cwd(&r, &r));
        assert!(!same_cwd(&r, &root.to_string_lossy()));
        #[cfg(unix)]
        assert!(
            same_cwd(&l, &r),
            "a symlink to the directory is the same directory"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `note_finished_unread`: a live finish's marker is persisted at once (and is idempotent);
    /// when the state cannot be saved the in-memory marker rolls back and nothing panics.
    #[test]
    fn note_finished_unread_persists_and_rolls_back_on_save_failure() {
        let root = temp_root("note-unread");
        let center = BackgroundCenter {
            coordination: Arc::new(Mutex::new(Coordination::load(&root))),
            workers: Default::default(),
        };
        center.note_finished_unread("process:1:2");
        assert!(center
            .coordination
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_unread("process:1:2"));
        assert!(
            Coordination::load(&root).is_unread("process:1:2"),
            "the live-finish marker is persisted to background-state.json"
        );
        // a repeat mark is idempotent
        center.note_finished_unread("process:1:2");
        assert_eq!(
            Coordination::load(&root).unread_uids(),
            vec!["process:1:2".to_string()]
        );

        // make the state path unwritable (a directory): save fails, the in-memory marker
        // rolls back, and the listener thread does not panic
        std::fs::remove_file(root.join("background-state.json")).unwrap();
        std::fs::create_dir(root.join("background-state.json")).unwrap();
        center.note_finished_unread("process:3:4");
        assert!(
            !center
                .coordination
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_unread("process:3:4"),
            "a failed save rolls the in-memory marker back"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `log_tail`: only the last lines and bytes come back, secrets are redacted, and anything
    /// that is not a regular file (a directory, a missing path, a FIFO) is never opened.
    #[test]
    fn log_tail_reads_only_the_tail_and_redacts_secrets() {
        let root = temp_root("log-tail");
        let path = root.join("many.log");
        let body: String = (0..LOG_TAIL_LINES + 30).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&path, body).unwrap();
        let p = path.to_string_lossy().into_owned();
        let tail = log_tail_redacted(&p, &[]).unwrap();
        let lines: Vec<&str> = tail.lines().collect();
        assert_eq!(lines.len(), LOG_TAIL_LINES);
        assert_eq!(lines[0], "line 30");
        assert_eq!(*lines.last().unwrap(), format!("line {}", LOG_TAIL_LINES + 29));

        // More than LOG_TAIL_BYTES: the start of the file is never read, and the partial first
        // line of the window is dropped.
        let big = root.join("big.log");
        let mut text = String::from("EARLY_MARKER\n");
        while text.len() <= LOG_TAIL_BYTES as usize + 1024 {
            text.push_str("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n");
        }
        text.push_str("TAIL_MARKER\n");
        std::fs::write(&big, text).unwrap();
        let big_tail = log_tail_redacted(&big.to_string_lossy(), &[]).unwrap();
        assert!(!big_tail.contains("EARLY_MARKER"), "only the tail bytes are read");
        assert!(big_tail.contains("TAIL_MARKER"));
        assert!(
            big_tail
                .lines()
                .all(|l| l == "TAIL_MARKER" || l.chars().all(|c| c == 'a')),
            "a partial leading line is dropped: {big_tail}"
        );

        let secrets = vec![crate::redact::Secret {
            name: "MY_TOKEN".into(),
            value: "SUPERSECRETVALUE123456".into(),
        }];
        let secret = root.join("secret.log");
        std::fs::write(&secret, "token is SUPERSECRETVALUE123456 ok\n").unwrap();
        let red = log_tail_redacted(&secret.to_string_lossy(), &secrets).unwrap();
        assert!(!red.contains("SUPERSECRETVALUE123456"));
        assert!(red.contains("[REDACTED MY_TOKEN]"));

        assert_eq!(log_tail_redacted(&root.to_string_lossy(), &[]), None);
        assert_eq!(
            log_tail_redacted(&root.join("missing.log").to_string_lossy(), &[]),
            None
        );
        #[cfg(unix)]
        {
            let fifo = root.join("pipe.log");
            let ok = std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                assert_eq!(log_tail_redacted(&fifo.to_string_lossy(), &[]), None);
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `session_meta`: the last meta entry wins (a rename appends a second meta line), and the
    /// scan stops at the first content entry.
    #[test]
    fn session_meta_takes_the_last_meta_entry() {
        let _guard = crate::ENV_MUTEX.lock().unwrap_or_else(|p| p.into_inner());
        let prev = std::env::var_os("TANGO_HOME");
        let root = temp_root("session-meta");
        std::env::set_var("TANGO_HOME", &root);
        let dir = root.join("sessions");
        std::fs::create_dir_all(&dir).unwrap();
        let first = json!({
            "kind": "meta", "id": "s-two", "createdAt": "2026-12-19T01:00:00.000Z",
            "cwd": "/first", "name": "first", "parent": "p"
        });
        let second = json!({
            "kind": "meta", "id": "s-two", "createdAt": "2026-12-19T01:00:00.000Z",
            "cwd": "/second", "name": "renamed", "parent": "p"
        });
        let message = json!({
            "kind": "message",
            "message": {"role": "user", "content": [{"type": "text", "text": "hi"}]},
        });
        std::fs::write(
            dir.join("s-two.jsonl"),
            format!("{first}\n{second}\n{message}\n"),
        )
        .unwrap();

        let meta = session_meta("s-two").expect("meta from a session with content");
        assert_eq!(
            meta["name"],
            json!("renamed"),
            "the last meta line is the authority: {meta}"
        );
        assert_eq!(meta["cwd"], json!("/second"), "{meta}");

        // meta lines alone are not content, so the session is not an item
        std::fs::write(dir.join("empty.jsonl"), format!("{first}\n{second}\n")).unwrap();
        assert!(session_meta("empty").is_none());

        // non-regular files are never opened
        std::fs::create_dir(dir.join("dir.jsonl")).unwrap();
        assert!(session_meta("dir").is_none());
        #[cfg(unix)]
        {
            let fifo = dir.join("pipe.jsonl");
            let ok = std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let _ = tx.send(session_meta("pipe").is_none());
                });
                assert_eq!(
                    rx.recv_timeout(std::time::Duration::from_secs(5)),
                    Ok(true),
                    "session_meta must stat-before-open and never block on a FIFO"
                );
            }
        }

        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `item_log`'s history branch bounds the output to [`LOG_TAIL_BYTES`] (dropping a partial
    /// leading line) and drops empty lines, like `log_tail`.
    #[test]
    fn item_log_caps_history_output_and_drops_empty_lines() {
        let _guard = crate::ENV_MUTEX.lock().unwrap_or_else(|p| p.into_inner());
        let prev = std::env::var_os("TANGO_HOME");
        let root = temp_root("history-output");
        std::env::set_var("TANGO_HOME", &root);
        let dir = root.join("bg-results");
        std::fs::create_dir_all(&dir).unwrap();
        let started = 1_700_005_000_000u64;

        // A single output line larger than the byte cap: the partial first line of the window
        // is dropped, so nothing complete is left.
        let pid = 4242u32;
        let big = format!("BIG_START{}", "a".repeat(LOG_TAIL_BYTES as usize + 1024));
        let line = json!({
            "id": "p1", "pid": pid, "startedAt": started, "endedAt": started + 1_000,
            "exit": 0, "cwd": "/w", "command": "cat", "output": big,
        });
        std::fs::write(dir.join("h.jsonl"), format!("{line}\n")).unwrap();
        let uid = crate::background::process_uid(pid, started);
        let it = item(&uid, "/w", BgStatus::Done, "2026-12-19T01:00:00.000Z");
        let log = Serve::item_log(&it);
        assert!(
            log.len() <= LOG_TAIL_BYTES as usize,
            "history output exceeded the byte cap: {} bytes",
            log.len()
        );
        assert!(
            log.is_empty(),
            "a single over-cap line leaves no complete line: {log}"
        );

        // A huge line followed by small lines and blank lines: only complete tail lines remain.
        let pid2 = 4343u32;
        let output = format!(
            "{}\n\nTAIL_MARKER\n\n\nsecond tail\n",
            "b".repeat(LOG_TAIL_BYTES as usize + 512)
        );
        let line = json!({
            "id": "p2", "pid": pid2, "startedAt": started, "endedAt": started + 1_000,
            "exit": 0, "cwd": "/w", "command": "cat", "output": output,
        });
        std::fs::write(dir.join("h.jsonl"), format!("{line}\n")).unwrap();
        let uid2 = crate::background::process_uid(pid2, started);
        let it2 = item(&uid2, "/w", BgStatus::Done, "2026-12-19T01:00:00.000Z");
        let log2 = Serve::item_log(&it2);
        assert_eq!(
            log2, "TAIL_MARKER\nsecond tail",
            "the partial first line and empty lines drop: {log2}"
        );

        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Assembly deduplicates: a live worker replaces its persisted session row (matched by
    /// session id) and also suppresses the row's uid, duplicate registry ids collapse, and
    /// sessions that are not task workers are ignored.
    #[test]
    fn assemble_overlays_live_workers_and_deduplicates() {
        let root = temp_root("assemble");
        let mut live = worker_session_item(&json!({
            "id": "w-live", "name": "task: live", "cwd": "/p",
            "createdAt": "2026-12-19T01:00:00.000Z", "parent": "p"
        }));
        live.status = BgStatus::Running;
        live.log_file = Some("/logs/live.jsonl".into());
        let mut live_workers = BTreeMap::new();
        live_workers.insert(live.uid.clone(), live);

        let src = Sources {
            live: vec![],
            results: vec![json!({
                "id": "p1", "pid": 111, "cwd": "/p", "command": "echo hi", "exit": 0,
                "startedAt": 1_700_000_000_000u64, "endedAt": 1_700_000_001_000u64,
                "output": "hi"
            })],
            registry: vec![
                json!({"id": "bg1", "name": "bg-bg1", "prompt": "do", "cwd": "/p", "status": "done"}),
                json!({"id": "bg1", "name": "dup", "prompt": "dup", "cwd": "/p", "status": "done"}),
            ],
            sessions: vec![
                json!({"id": "w-live", "name": "task: live", "cwd": "/p",
                    "createdAt": "2026-12-19T01:00:00.000Z", "parent": "p"}),
                json!({"id": "w-hist", "name": "task: hist", "cwd": "/p",
                    "createdAt": "2026-12-19T00:00:00.000Z", "parent": "p"}),
                json!({"id": "main", "name": "chat", "cwd": "/p",
                    "createdAt": "2026-12-19T00:00:00.000Z"}),
                json!({"id": "notworker", "name": "chat", "cwd": "/p",
                    "createdAt": "2026-12-19T00:00:00.000Z", "parent": "p"}),
            ],
            live_workers,
        };
        let items = assemble(&src);
        let uids: Vec<&str> = items.iter().map(|i| i.uid.as_str()).collect();
        assert_eq!(
            uids,
            vec![
                "process:111:1700000000000",
                "task:bg1",
                "worker:p:w-hist",
                "worker:p:w-live"
            ]
        );
        assert_eq!(items[1].title, "do", "the first registry row wins over a duplicate id");
        let w_live = items.iter().find(|i| i.uid == "worker:p:w-live").unwrap();
        assert_eq!(w_live.status, BgStatus::Running, "the live worker replaces its persisted row");
        assert_eq!(w_live.log_file.as_deref(), Some("/logs/live.jsonl"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
