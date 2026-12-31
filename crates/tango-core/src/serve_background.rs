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
    BgWorkItem, Coordination, OnComplete,
};
use crate::agent::Shared;
use std::collections::BTreeMap;
use std::io::{BufRead, Read, Seek, SeekFrom};

/// Lines of a log file `background_show` returns at most (the tail).
pub const LOG_TAIL_LINES: usize = 40;
/// Bytes `background_show` reads from the end of a log file at most: a log is never read whole.
pub const LOG_TAIL_BYTES: u64 = 64 * 1024;
/// The longest a result tail inside `reconcile_prompt` may be (characters); the full log is one
/// `background_show` away.
pub const RECONCILE_TAIL_CHARS: usize = 1200;
/// The most items one `reconcile_prompt` text enumerates; the rest are counted.
pub const RECONCILE_MAX_ITEMS: usize = 12;
/// The exact final sentence of `reconcile_prompt`. The model answers `…` (or nothing) when
/// no user-facing note is needed; the TUI suppresses a final response of exactly `…`.
pub const RECONCILE_CLOSING: &str =
    "Evaluate whether follow-up work is needed. For work the user is waiting for, proactively report success, failure, or partial completion, key evidence, what remains running, and the next step (or say it is done). Group related results; distinguish process exit from verified delivery. Continue safe, authorized follow-up without waiting for another prompt; explain any blocker. Never restart intentionally stopped work. Reply … only for internal noise or outcomes already reported to the user.";

/// The Background Center's two sources the serve owns: durable coordination (unread marks,
/// completion policy, receipts) and the live `task` worker book shared with the task runner.
pub struct BackgroundCenter {
    pub coordination: Shared<Coordination>,
    pub workers: Shared<BTreeMap<String, BgWorkItem>>,
    /// The reconcile batch claimed by a turn that is running or queued on the worker lane:
    /// `(uids, endedAt ms of each uid, whether the turn is a background reconcile)`. Only the
    /// worker that runs the claimed turn settles it — on success the uids are marked handled
    /// (and the watermark advanced past their end times); on failure or interruption they are
    /// dropped unmarked and stay pending. An ordinary user prompt claims the pending continue
    /// completions it rides with the same mechanism, so a receipt is marked only when the turn
    /// that carried it succeeded. Guarded by the worker lane, which is serial.
    pub claimed: Mutex<Option<ClaimedBatch>>,
    /// Set once this serve start finished its first prompt: a restart never starts an automatic
    /// reconcile turn (the pending results ride the next user prompt), so before that a
    /// `background_reconcile` is declined.
    pub prompted: AtomicBool,
}

/// A batch claimed by the turn currently running (or the next one queued): see
/// [`BackgroundCenter::claimed`].
#[derive(Clone, Debug, Default)]
pub struct ClaimedBatch {
    pub uids: Vec<String>,
    /// Each claimed uid's end time in ms since the epoch (0 when unknown), for the
    /// `[background results]` watermark.
    pub ended: BTreeMap<String, u64>,
    /// True: the turn is the background reconcile itself; its reply is the turn's result
    /// (`{started: true, batch}`). False: an ordinary prompt that rides the batch.
    pub reconcile: bool,
}

impl ClaimedBatch {
    /// The latest end time among the batch's items, 0 when none is known.
    pub fn latest_end(&self) -> u64 {
        self.ended.values().copied().max().unwrap_or(0)
    }
}

impl BackgroundCenter {
    pub fn new(workers: Shared<BTreeMap<String, BgWorkItem>>) -> BackgroundCenter {
        BackgroundCenter {
            coordination: Arc::new(Mutex::new(Coordination::load(&crate::paths::tango_dir()))),
            workers,
            claimed: Mutex::new(None),
            prompted: AtomicBool::new(false),
        }
    }

    /// Mark a live finish in persisted coordination — [`background::mark_finished`]: only a
    /// failure or an unhandled `notify` completion becomes unread, the rest go straight to
    /// History — and hand back the item carrying that marker, so the `finished` frame and
    /// `background_list`/`background_show` (and a restart) all agree. Best-effort: a listener
    /// thread must not panic, and a save failure rolls the in-memory marker back
    /// (`Coordination::mark_unread`).
    ///
    /// [`background::mark_finished`]: crate::background::mark_finished
    pub fn note_finished(&self, item: BgWorkItem) -> BgWorkItem {
        let mut co = self.coordination.lock().unwrap_or_else(|p| p.into_inner());
        crate::background::mark_finished(&mut co, item)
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

/// An item's effective completion policy: coordination's explicit policy wins, else the item's
/// own default (a live shell process's recorded `onComplete`, `notify` for `/bg`, `/subagent`
/// and `task` workers).
pub fn effective_policy(item: &BgWorkItem, co: &Coordination) -> OnComplete {
    co.policy(&item.uid).unwrap_or(item.on_complete)
}

/// The finished `continue`-policy items still owed a reconciliation: status is not `Running`
/// (finished means done, failed, stopped or unknown), effective policy is `continue` (a `notify`
/// item is never in this batch — a later explicit policy in coordination can override a process
/// default both ways), and the receipt is not already handled (or held by a turn in flight:
/// `claimed` is the batch already riding a running/queued prompt or reconcile). `only` restricts
/// the selection to those uids when given. Sorted by uid, so a batch is deterministic.
pub fn pending_continue(
    items: Vec<BgWorkItem>,
    co: &Coordination,
    claimed: &[String],
    only: Option<&[String]>,
) -> Vec<BgWorkItem> {
    let mut kept: Vec<BgWorkItem> = items
        .into_iter()
        .filter(|i| i.status != BgStatus::Running)
        .filter(|i| effective_policy(i, co) == OnComplete::Continue)
        .filter(|i| !co.is_handled(&i.uid))
        .filter(|i| !claimed.iter().any(|c| c == &i.uid))
        .filter(|i| only.map_or(true, |u| u.iter().any(|x| x == &i.uid)))
        .collect();
    kept.sort_by(|a, b| a.uid.cmp(&b.uid));
    kept
}

/// Milliseconds since the epoch of an ISO-8601 UTC timestamp (`2026-12-19T01:00:00.000Z`), 0
/// when it is not that shape.
pub fn iso_ms_value(iso: &str) -> u64 {
    // YYYY-MM-DDTHH:MM:SS(.mmm)Z
    let b = iso.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return 0;
    }
    let n = |r: std::ops::Range<usize>| -> Option<i64> { iso.get(r)?.parse::<i64>().ok() };
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(s)) =
        (n(0..4), n(5..7), n(8..10), n(11..13), n(14..16), n(17..19))
    else {
        return 0;
    };
    let ms: i64 = if b.len() >= 24 && b[19] == b'.' {
        n(20..23).unwrap_or(0)
    } else {
        0
    };
    // days from civil (Howard Hinnant's algorithm)
    let y = if mo <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + h * 3600 + mi * 60 + s;
    if secs < 0 {
        return 0;
    }
    (secs as u64) * 1000 + ms.clamp(0, 999) as u64
}

fn ms_iso(ms: u64) -> String {
    crate::session::iso_of(std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms))
}

fn kind_label(kind: BgKind) -> &'static str {
    match kind {
        BgKind::Process => "shell process",
        BgKind::Bg => "/bg task",
        BgKind::Subagent => "/subagent task",
        BgKind::Task => "task worker",
    }
}

fn status_label(status: BgStatus) -> &'static str {
    match status {
        BgStatus::Running => "running",
        BgStatus::Done => "done",
        BgStatus::Failed => "failed",
        BgStatus::Stopped => "stopped",
        BgStatus::Unknown => "unknown",
    }
}

/// Cut a text to at most `max` characters (UTF-8 safe), marking the cut.
fn take_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head}…")
}

/// How the model opens the full log/session of `item`.
fn open_hint(item: &BgWorkItem) -> String {
    match item.kind {
        BgKind::Process => format!(
            "full log: background_show {{\"uid\": \"{}\"}}",
            item.uid
        ),
        BgKind::Bg | BgKind::Subagent => match &item.worktree {
            Some(w) => format!(
                "full log: background_show {{\"uid\": \"{}\"}}; worktree {w}; session {} (open with /resume)",
                item.uid,
                item.session_id.as_deref().unwrap_or("unknown")
            ),
            None => format!(
                "full log: background_show {{\"uid\": \"{}\"}}; session {} (open with /resume)",
                item.uid,
                item.session_id.as_deref().unwrap_or("unknown")
            ),
        },
        BgKind::Task => format!(
            "full log: background_show {{\"uid\": \"{}\"}}; session {} (open with /resume)",
            item.uid,
            item.session_id.as_deref().unwrap_or("unknown")
        ),
    }
}

/// The reconciliation prompt for a batch: every item's kind, redacted command/prompt title,
/// status, start and end times, and a bounded redacted result tail (`tails` maps uid → the
/// item's tail, already bounded and redacted by the caller — the item's own log), plus how to
/// open the full log, and the closing instruction ([`RECONCILE_CLOSING`]).
pub fn reconcile_prompt(items: &[BgWorkItem], tails: &BTreeMap<String, String>) -> String {
    let mut out = String::from(
        "[background results] Background work finished since the last prompt. Their results are below; do not poll for them. Evaluate whether follow-up work is needed.\n",
    );
    for (n, item) in items.iter().take(RECONCILE_MAX_ITEMS).enumerate() {
        let title = take_chars(item.title.trim(), 300);
        let status = if item.status == BgStatus::Failed { "failed" } else { status_label(item.status) };
        out.push_str(&format!("\n{}. {} ({}) · {} · \"{}\"\n", n + 1, kind_label(item.kind), item.uid, status, title));
        let ended = item
            .ended_at
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|iso| format!("ended at {iso}"))
            .unwrap_or_else(|| "end time unknown".to_string());
        let started = if item.started_at.is_empty() { "start time unknown" } else { &item.started_at };
        out.push_str(&format!("   started {started}, {ended}\n"));
        if let Some(pid) = item.pid {
            out.push_str(&format!("   pid {pid}\n"));
        }
        if item.kind == BgKind::Process {
            let ending = match item.status {
                BgStatus::Done => "exit 0",
                BgStatus::Failed => "exited with a non-zero status",
                BgStatus::Stopped => "stopped by a signal",
                _ => "exit status unknown",
            };
            out.push_str(&format!("   {ending}\n"));
        }
        let tail = tails.get(&item.uid).map(|t| t.trim()).unwrap_or("");
        if tail.is_empty() {
            out.push_str("   (no output available)\n");
        } else {
            out.push_str("   result tail:\n");
            for line in tail.lines() {
                out.push_str("     ");
                out.push_str(line);
                out.push('\n');
            }
        }
        out.push_str(&format!("   {}\n", open_hint(item)));
    }
    if items.len() > RECONCILE_MAX_ITEMS {
        out.push_str(&format!(
            "\n(and {} more finished items; background_list shows them)\n",
            items.len() - RECONCILE_MAX_ITEMS
        ));
    }
    out.push('\n');
    out.push_str(RECONCILE_CLOSING);
    out.push('\n');
    out
}

/// The list reply: coordinated items relevant to `cwd` (Running always; a finished item when
/// `all_dirs` or it belongs to `cwd`), sorted by `started_at` descending, plus counts.
fn finish_list(mut items: Vec<BgWorkItem>, cwd: &str, all_dirs: bool, co: &Coordination) -> Value {
    items.retain(|i| i.status == BgStatus::Running || all_dirs || same_cwd(&i.cwd, cwd));
    let mut kept: Vec<BgWorkItem> = items.into_iter().map(|i| coordinate(i, co)).collect();
    kept.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    let running = kept.iter().filter(|i| i.status == BgStatus::Running && !i.is_resource()).count();
    let resources = kept.iter().filter(|i| i.is_resource()).count();
    let unread = kept.iter().filter(|i| i.unread && !i.is_resource()).count();
    json!({
        "items": kept.iter().map(|i| i.to_json()).collect::<Vec<_>>(),
        "running": running,
        "resources": resources,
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

/// The end time (ms since the epoch) of the item whose uid is `uid`, for the watermark: a
/// shell process's own `bgresults` line `endedAt` when one exists (the exact number the default
/// `[background results]` compares against), else the item's ISO `endedAt`.
fn result_line_ended_at(uid: &str, iso_ended: Option<&str>) -> u64 {
    if uid.starts_with("process:") {
        if let Some(t) = find_result(uid).and_then(|l| l.get("endedAt").and_then(|v| v.as_u64())) {
            return t;
        }
    }
    iso_ended.map(iso_ms_value).unwrap_or(0)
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

    /// The finished `continue`-policy items still owed a reconciliation, assembled from this
    /// serve's catalog (`all_dirs`: every directory; else the serve's own cwd), coordinated and
    /// minus the receipts already handled or riding a turn in flight. `only` restricts it to
    /// those uids.
    pub fn background_pending(&self, only: Option<&[String]>) -> Vec<BgWorkItem> {
        let cwd = self.cwd();
        let mut items = assemble(&self.background_sources(&cwd, only.is_some()));
        if only.is_none() {
            items.retain(|i| i.status == BgStatus::Running || same_cwd(&i.cwd, &cwd));
        }
        // the caller may already hold the claim lock (claim_fresh): `claimed_uids_locked` and
        // the coordination lock are never taken in the opposite order
        let claimed = self
            .background
            .claimed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|c| c.uids.clone())
            .unwrap_or_default();
        let co = self.background.coordination.lock().unwrap_or_else(|p| p.into_inner());
        pending_continue(items, &co, &claimed, only)
    }

    /// [`background_pending`] from a caller that already holds the claim lock: it takes the
    /// claimed-uids exclusion from the lock it was handed instead of re-locking (claiming is
    /// what is about to happen, so nothing is excluded yet).
    fn background_pending_unclaimed(&self, only: Option<&[String]>) -> Vec<BgWorkItem> {
        let cwd = self.cwd();
        let mut items = assemble(&self.background_sources(&cwd, only.is_some()));
        if only.is_none() {
            items.retain(|i| i.status == BgStatus::Running || same_cwd(&i.cwd, &cwd));
        }
        let co = self.background.coordination.lock().unwrap_or_else(|p| p.into_inner());
        pending_continue(items, &co, &[], only)
    }

    /// The reconciliation prompt text for a batch: each item's own bounded, redacted log tail
    /// (the same tail `background_show` returns), capped at [`RECONCILE_TAIL_CHARS`] and redacted
    /// once more so a title or a path cannot leak a known secret either, rendered by
    /// [`reconcile_prompt`].
    pub fn reconcile_prompt_for(&self, items: &[BgWorkItem]) -> String {
        let secrets = crate::redact::known_secrets();
        let tails: BTreeMap<String, String> = items
            .iter()
            .map(|i| {
                let tail = take_chars(&Self::item_log(i), RECONCILE_TAIL_CHARS);
                (i.uid.clone(), crate::redact::redact_text(&tail, &secrets))
            })
            .collect();
        let clean: Vec<BgWorkItem> = items
            .iter()
            .map(|i| {
                let mut i = i.clone();
                i.title = crate::redact::redact_text(&i.title, &secrets);
                i
            })
            .collect();
        crate::redact::redact_text(&reconcile_prompt(&clean, &tails), &secrets)
    }

    /// The claimed batch's claim record (uids → end time ms) for `uids`.
    fn claim_of(&self, uids: &[String], items: &[BgWorkItem], reconcile: bool) -> ClaimedBatch {
        let mut ended = BTreeMap::new();
        for uid in uids {
            let at = items
                .iter()
                .find(|i| &i.uid == uid)
                .map(|i| result_line_ended_at(uid, i.ended_at.as_deref()))
                .unwrap_or(0);
            ended.insert(uid.clone(), at);
        }
        ClaimedBatch {
            uids: uids.to_vec(),
            ended,
            reconcile,
        }
    }

    /// Claim the pending continue completions (or `only`, checked against the same rule) for the
    /// turn about to run. Returns the batch and its claim so the worker can settle it: the uids
    /// become handled only when that turn's outcome is recorded (Ok). A turn already claimed a
    /// batch: nothing new is claimed, and the existing claim is returned when `only` differs
    /// from it — the batch already riding that turn wins, the same rule as a user prompt riding
    /// a queued reconcile. `None`: nothing eligible (notify-only / handled / running).
    pub fn claim_background(
        &self,
        only: Option<&[String]>,
        reconcile: bool,
    ) -> Option<(Vec<BgWorkItem>, ClaimedBatch)> {
        let existing;
        {
            // one guard, one check: a fresh claim is made under THIS lock (a fresh claim never
            // re-locks `claimed` — that would deadlock on the non-reentrant mutex)
            let mut cur = self.background.claimed.lock().unwrap_or_else(|p| p.into_inner());
            match cur.as_ref() {
                Some(c) => {
                    let same = match only {
                        Some(o) => o == c.uids.as_slice(),
                        None => c.reconcile,
                    };
                    existing = same.then(|| c.clone());
                }
                None => {
                    let items = self.background_pending_unclaimed(only);
                    if items.is_empty() {
                        return None;
                    }
                    let uids: Vec<String> = items.iter().map(|i| i.uid.clone()).collect();
                    let claim = self.claim_of(&uids, &items, reconcile);
                    *cur = Some(claim.clone());
                    return Some((items, claim));
                }
            }
        }
        let c = existing?;
        let co = self.background.coordination.lock().unwrap_or_else(|p| p.into_inner());
        let items = c
            .uids
            .iter()
            .filter_map(|uid| self.item_by_uid(uid))
            .map(|it| coordinate(it, &co))
            .collect();
        Some((items, c))
    }

    /// The harness context for a user prompt that rides a claimed batch (a claim taken by the
    /// prompt itself, not a reconcile command): the same enumeration the reconcile turn would
    /// send, appended before the user's message. `None` for a reconcile claim (its own text is
    /// already that prompt) or when nothing is claimed.
    pub fn claimed_ride_context(&self) -> Option<String> {
        let claimed = self
            .background
            .claimed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()?;
        if claimed.reconcile {
            return None;
        }
        let co = self
            .background
            .coordination
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let items: Vec<BgWorkItem> = claimed
            .uids
            .iter()
            .filter_map(|uid| self.item_by_uid(uid))
            .map(|it| coordinate(it, &co))
            .collect();
        drop(co);
        if items.is_empty() {
            return None;
        }
        Some(self.reconcile_prompt_for(&items))
    }

    /// Settle the claimed batch after its turn's outcome is known. `ok`: mark every claimed uid
    /// handled (at `at`, one save) and advance the agent's `[background results]` watermark past
    /// the batch's latest end time, so the next prompt does not repeat them. Not ok: drop the
    /// claim unmarked; the items stay pending and are offered again. Idempotent: a uid already
    /// handled is skipped.
    pub fn settle_background(&self, agent: &mut A, ok: bool) {
        let claim = self
            .background
            .claimed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        let Some(claim) = claim else {
            return;
        };
        if !ok {
            return;
        }
        let at = ms_iso(now_ms());
        {
            let mut co = self.background.coordination.lock().unwrap_or_else(|p| p.into_inner());
            for uid in &claim.uids {
                if co.is_handled(uid) {
                    continue;
                }
                // mark_handled persists each time; a failed save rolls that uid back and leaves
                // it pending (retried by the next prompt), the rest still get their receipt
                let _ = co.mark_handled(uid, at.clone());
            }
        }
        agent.mark_background_told(claim.latest_end());
    }

    /// Drop the claim itself (no receipt written, no outcome known): a user prompt was queued
    /// behind the reconcile turn that owned it, so that turn's reply is not the batch's result —
    /// the batch rides the queued prompt, whose own turn re-claims it. The uid list and end
    /// times are kept as `pending_carry` so a failure of that prompt still leaves them to be
    /// offered again (only `is_handled` matters for that: nothing was marked).
    pub fn settle_background_claim(&self) {
        let _ = self
            .background
            .claimed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
    }

    /// True when the directory's ended processes after `since_ms` include one still owed the
    /// model (`continue` policy and not already reconciled): then `[background results]` is
    /// worth telling; when every one of them is `notify` or already handled, there is nothing
    /// the model should be told.
    pub fn any_continue_results(&self, cwd: &str, since_ms: u64) -> bool {
        let co = self.background.coordination.lock().unwrap_or_else(|p| p.into_inner());
        crate::bgresults::read(cwd).iter().any(|l| {
            l["endedAt"].as_u64().is_some_and(|t| t > since_ms)
                && co.policy(&crate::background::result_item(l).uid) != Some(OnComplete::Notify)
        })
    }

    /// This serve has run its first prompt: from now on `background_reconcile` may start a
    /// turn (a restart never does before a prompt).
    pub fn mark_background_prompted(&self) {
        self.background.prompted.store(true, Ordering::SeqCst);
    }

    /// The `[background results]` note for the live serve's agent: the default
    /// `bgresults::announce` minus processes whose completion was already reconciled (a
    /// `continue` result claimed by a reconcile or riding a prompt marks its uid handled and
    /// advances the watermark past its end time), so a result is never delivered twice.
    pub fn background_results_note(&self, cwd: &str, since_ms: u64) -> Option<String> {
        let handled: std::collections::BTreeSet<String> = {
            let co = self.background.coordination.lock().unwrap_or_else(|p| p.into_inner());
            crate::bgresults::read(cwd)
                .iter()
                .filter_map(|l| {
                    let uid = crate::background::result_item(l).uid;
                    co.is_handled(&uid).then_some(uid)
                })
                .collect()
        };
        crate::bgresults::announce_filtered(cwd, since_ms, &|l: &Value| {
            !handled.contains(&crate::background::result_item(l).uid)
        })
    }

    /// `background_reconcile`: the model channel's request (from a TUI at a safe boundary, or a
    /// client) to reconcile the finished `continue` completions in ONE normal prompt turn on the
    /// worker lane. `only` (`uids`) restricts the batch to those uids (still checked against the
    /// rule: finished, `continue`, unhandled). The reply is `{started: false, reason}` when
    /// nothing can start — `"notify-only"` (no eligible continue item: only notify items,
    /// already handled, still running, or nothing at all; nothing is marked), `"busy"` (a turn
    /// in flight, queued prompts, or the agent busy — a user prompt racing this wins and the
    /// batch rides that prompt), or `"restart"` (no user prompt yet since this serve started: a
    /// restart never starts an automatic turn; the results ride the first prompt). Otherwise the
    /// batch is claimed and ONE prompt job is queued (text = `reconcile_prompt`, display
    /// "后台结果处理", `displayKind: "background"`, `auto: true`, `reconcile: [uids]`) and the
    /// reply is `{started: true, batch: [uids]}`; receipts are marked handled only when that
    /// turn's outcome is recorded.
    pub fn background_reconcile(&self, cmd: &Value, only: Option<Vec<String>>) -> Value {
        // a declined reply is still a reply: send it, or the client waits forever
        let decline = |reason: &str| {
            let data = json!({"started": false, "reason": reason});
            self.ok(cmd, data.clone());
            data
        };
        if !self.background.prompted.load(Ordering::SeqCst) {
            return decline("restart");
        }
        let only_ref = only.as_deref();
        // busy: a turn in flight, queued prompts, or the agent's inbox busy. Checked before
        // claiming: nothing is claimed (or marked) for a turn that will not start.
        {
            let f = self.flow.lock().unwrap_or_else(|p| p.into_inner());
            if f.in_flight || !f.queued.is_empty() {
                return decline("busy");
            }
            drop(f);
            if self.inbox.lock().unwrap_or_else(|p| p.into_inner()).is_busy() {
                return decline("busy");
            }
        }
        // idle: claim under the flow lock (the same lock `dispatch` holds when it decides
        // whether a user prompt is queued), so a concurrent prompt cannot slip in between the
        // check above and the claim.
        let Some(tx) = self.jobs.lock().unwrap().clone() else { return decline("unavailable") };
        let mut flow = self.flow.lock().unwrap();
        if flow.in_flight || !flow.queued.is_empty() {
            return decline("busy");
        }
        let Some((items, claim)) = self.claim_background(only_ref, true) else {
            return decline("notify-only");
        };
        let text = self.reconcile_prompt_for(&items);
        let wait = cmd["waitForOutcome"] == true;
        let job = json!({
            "cmd":"prompt", "text":text, "display":"后台结果处理",
            "displayKind":"background", "auto":true, "reconcile":claim.uids,
            "id":if wait { cmd["id"].clone() } else { Value::Null },
            "waitForOutcome":wait
        });
        flow.in_flight = true;
        flow.running_text = Some(text);
        let gen = flow.gen;
        if tx.send(Job::Cmd(job, gen, false)).is_err() {
            flow.in_flight = false;
            flow.running_text = None;
            self.background.claimed.lock().unwrap().take();
            return decline("unavailable");
        }
        let data = json!({"started":true,"batch":claim.uids,"count":claim.uids.len()});
        if !wait { self.ok(cmd, data.clone()); }
        data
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
            resource_kind: "job".into(),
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

    #[test]
    fn service_is_visible_but_is_not_running_work() {
        let mut service = item("process:42:1", "/w", BgStatus::Running, "now");
        service.resource_kind = "service".into();
        let co = Coordination::load(&temp_root("resource-count"));
        let list = finish_list(vec![service], "/w", false, &co);
        assert_eq!(list["running"], 0);
        assert_eq!(list["resources"], 1);
        assert_eq!(list["items"][0]["resourceKind"], "service");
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

    /// `note_finished`: a live finish is marked unread only when it deserves attention — a
    /// failure, or an unhandled `notify` completion of a process/`bg` item; a done `continue`
    /// result, a task/subagent worker (its summary is written back into the session) and a
    /// stop go straight to History. The marker is persisted at once (idempotent), and when the
    /// state cannot be saved the in-memory marker rolls back and nothing panics.
    #[test]
    fn note_finished_marks_only_attention_finishes_and_rolls_back_on_save_failure() {
        let root = temp_root("note-unread");
        let center = BackgroundCenter {
            coordination: Arc::new(Mutex::new(Coordination::load(&root))),
            workers: Default::default(),
            claimed: Mutex::new(None),
            prompted: AtomicBool::new(false),
        };
        let item = |uid: &str, kind: crate::background::BgKind, status: crate::background::BgStatus, on: crate::background::OnComplete| {
            crate::background::BgWorkItem {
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
            }
        };
        use crate::background::{BgKind, BgStatus, OnComplete};

        // a failed shell process is unread, and the returned item carries that answer
        let failed = center.note_finished(item("process:1:2", BgKind::Process, BgStatus::Failed, OnComplete::Continue));
        assert!(failed.unread);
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
        center.note_finished(item("process:1:2", BgKind::Process, BgStatus::Failed, OnComplete::Continue));
        assert_eq!(
            Coordination::load(&root).unread_uids(),
            vec!["process:1:2".to_string()]
        );

        // a done `continue` result, a done task/subagent worker and a stop stay quiet
        for (uid, kind, status, on) in [
            ("process:2:2", BgKind::Process, BgStatus::Done, OnComplete::Continue),
            ("task:a", BgKind::Task, BgStatus::Done, OnComplete::Notify),
            ("sub:b", BgKind::Subagent, BgStatus::Done, OnComplete::Notify),
            ("process:3:3", BgKind::Process, BgStatus::Stopped, OnComplete::Notify),
        ] {
            let out = center.note_finished(item(uid, kind, status, on));
            assert!(!out.unread, "{uid} goes straight to History");
            assert!(!Coordination::load(&root).is_unread(uid));
        }

        // a done `notify` /bg task is unread until its receipt is handled or it is read
        let bg = center.note_finished(item("bg:c", BgKind::Bg, BgStatus::Done, OnComplete::Notify));
        assert!(bg.unread);

        // make the state path unwritable (a directory): save fails, the in-memory marker
        // rolls back, and the listener thread does not panic
        std::fs::remove_file(root.join("background-state.json")).unwrap();
        std::fs::create_dir(root.join("background-state.json")).unwrap();
        let out = center.note_finished(item("process:4:5", BgKind::Process, BgStatus::Failed, OnComplete::Continue));
        assert!(!out.unread, "a failed save rolls the in-memory marker back");
        assert!(
            !center
                .coordination
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_unread("process:4:5"),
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
        let _guard = crate::env_guard();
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
        let _guard = crate::env_guard();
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
    /// `reconcile_prompt`: enumerates every item's kind, status, timestamps and bounded tail,
    /// says how to open the full log, and ends with the exact closing sentence.
    #[test]
    fn reconcile_prompt_enumerates_items_and_ends_with_the_exact_sentence() {
        let mut a = item("process:1:2", "/w", BgStatus::Done, "2026-12-19T01:00:00.000Z");
        a.title = "gh run watch 1".into();
        a.ended_at = Some("2026-12-19T01:02:03.000Z".into());
        a.pid = Some(4242);
        let mut b = item("task:bg9", "/w", BgStatus::Failed, "2026-12-19T00:00:00.000Z");
        b.kind = BgKind::Bg;
        b.title = "write the report".into();
        b.session_id = Some("s9".into());
        let mut tails = BTreeMap::new();
        tails.insert("process:1:2".to_string(), "line one\nALL TESTS PASSED".to_string());
        let text = reconcile_prompt(&[a, b], &tails);
        for needle in [
            "shell process (process:1:2)",
            "done",
            "gh run watch 1",
            "started 2026-12-19T01:00:00.000Z",
            "ended at 2026-12-19T01:02:03.000Z",
            "pid 4242",
            "1. shell process (process:1:2) · done · \"gh run watch 1\"",
        ] {
            assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
        }
        assert!(text.contains("line one") && text.contains("ALL TESTS PASSED"), "{text}");
        assert!(text.contains("2. /bg task (task:bg9) · failed · \"write the report\""), "{text}");
        assert!(text.contains("background_show {\"uid\": \"process:1:2\"}"), "open hint: {text}");
        assert!(text.contains("/resume"), "session hint for a task: {text}");
        assert!(text.contains("(no output available)"), "empty tail is said: {text}");
        assert!(
            text.trim_end().ends_with(RECONCILE_CLOSING),
            "ends with the exact closing sentence:\n{text}"
        );
        assert!(text.contains("success, failure, or partial completion"));
        assert!(text.contains("next step"));
        assert!(text.contains("already reported"));
        assert!(RECONCILE_CLOSING.starts_with("Evaluate whether follow-up work is needed."));
    }

    /// The reconcile prompt is bounded and redacted: a huge tail is cut, and a secret is
    /// replaced by its redaction marker rather than sent to the model.
    #[test]
    fn reconcile_prompt_redacts_and_bounds_tails() {
        let mut a = item("process:7:8", "/w", BgStatus::Done, "2026-12-19T01:00:00.000Z");
        a.title = "echo weird-data".into();
        let long: String = std::iter::repeat("x").take(5000).collect();
        let mut tails = BTreeMap::new();
        tails.insert("process:7:8".to_string(), long);
        let text = reconcile_prompt(&[a.clone()], &tails);
        assert!(
            text.len() < RECONCILE_MAX_ITEMS * (RECONCILE_TAIL_CHARS * 4 + 2000),
            "bounded: {}",
            text.len()
        );
        assert!(text.contains("xxxx") , "the tail is there: {text}");
        // the caller's bounded, redacted tail path: a secret in the output never reaches the text
        let _guard = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        let root = temp_root("reconcile-redact");
        std::env::set_var("TANGO_HOME", &root);
        let cwd = root.to_string_lossy().into_owned();
        std::fs::write(root.join("env"), "RECONCILE_TEST_TOKEN=SUPERSECRETVALUE123456\n").unwrap();
        let dir = root.join("bg-results");
        std::fs::create_dir_all(&dir).unwrap();
        let pid = 6161u32;
        let started = 1_700_006_000_000u64;
        let mut line = json!({
            "id": "p6161", "pid": pid, "startedAt": started, "endedAt": started + 1_000,
            "exit": 0, "cwd": cwd, "command": "deploy", "output": "",
        });
        line["output"] = json!(format!("using SUPERSECRETVALUE123456 to deploy\n{}", "y".repeat(5000)));
        std::fs::write(dir.join("h.jsonl"), format!("{line}\n")).unwrap();
        let uid = crate::background::process_uid(pid, started);
        let mut it = item(&uid, &cwd, BgStatus::Done, "2026-12-19T01:00:00.000Z");
        it.title = "deploy".into();
        let mut co = Coordination::load(&root);
        let pending = pending_continue(vec![it], &co, &[], None);
        let secrets = crate::redact::known_secrets();
        let tails: BTreeMap<String, String> = pending
            .iter()
            .map(|i| {
                let tail = take_chars(&Serve::item_log(i), RECONCILE_TAIL_CHARS);
                (i.uid.clone(), crate::redact::redact_text(&tail, &secrets))
            })
            .collect();
        let text = crate::redact::redact_text(&reconcile_prompt(&pending, &tails), &secrets);
        assert!(!text.contains("SUPERSECRETVALUE123456"), "secret leaked: {text}");
        assert!(text.contains("[REDACTED"), "the redaction marker is there: {text}");
        let tail_part = text.split("result tail:").nth(1).unwrap_or("");
        // the tail is cut at RECONCILE_TAIL_CHARS (1200) chars, not the 5000-char output
        assert!(tail_part.len() < RECONCILE_TAIL_CHARS + 800, "tail not bounded: {}", tail_part.len());
        assert!(tail_part.contains('…'), "the cut is marked: {tail_part}");
        co.set_policy(&uid, Some(OnComplete::Notify));
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The batch selection: `notify` excluded, `Running` excluded, handled excluded, an
    /// explicit coordination policy overrides the item default, and a claim removes the uid.
    #[test]
    fn pending_continue_selects_only_finished_unhandled_continue_items() {
        let root = temp_root("pending");
        let mut co = Coordination::load(&root);
        let mut notify = item("process:1:1", "/w", BgStatus::Done, "2026-12-19T01:00:00.000Z");
        notify.on_complete = OnComplete::Notify;
        let mut running = item("process:2:2", "/w", BgStatus::Running, "2026-12-19T01:00:00.000Z");
        running.on_complete = OnComplete::Continue;
        let handled = item("process:3:3", "/w", BgStatus::Failed, "2026-12-19T01:00:00.000Z");
        co.mark_handled("process:3:3", "2026-12-19T01:05:00.000Z").unwrap();
        let cont = item("process:4:4", "/w", BgStatus::Done, "2026-12-19T01:00:00.000Z");
        // coordination policy overrides the item default in both directions
        let mut overridden_to_notify = item("process:5:5", "/w", BgStatus::Done, "2026-12-19T01:00:00.000Z");
        overridden_to_notify.on_complete = OnComplete::Continue;
        co.set_policy("process:5:5", Some(OnComplete::Notify));
        let overridden_to_continue = item("process:6:6", "/w", BgStatus::Stopped, "2026-12-19T01:00:00.000Z");
        let mut overridden_to_continue = overridden_to_continue;
        overridden_to_continue.on_complete = OnComplete::Notify;
        co.set_policy("process:6:6", Some(OnComplete::Continue));
        let all = vec![notify, running, handled, cont, overridden_to_notify, overridden_to_continue];
        let batch: Vec<String> = pending_continue(all.clone(), &co, &[], None)
            .into_iter()
            .map(|i| i.uid)
            .collect();
        assert_eq!(batch, vec!["process:4:4".to_string(), "process:6:6".to_string()]);
        // a claimed uid is not offered again
        let claimed = vec!["process:4:4".to_string()];
        let batch2: Vec<String> = pending_continue(all.clone(), &co, &claimed, None)
            .into_iter()
            .map(|i| i.uid)
            .collect();
        assert_eq!(batch2, vec!["process:6:6".to_string()]);
        // restricted to uids naming only notify items: nothing eligible
        let only = vec!["process:1:1".to_string(), "process:5:5".to_string()];
        assert!(pending_continue(all.clone(), &co, &[], Some(&only)).is_empty());
        let only = vec!["process:4:4".to_string()];
        assert_eq!(
            pending_continue(all, &co, &[], Some(&only)).len(),
            1,
            "uids restrict the batch"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// ISO timestamps round-trip to the same ms `iso_of` produced.
    #[test]
    fn iso_ms_value_parses_iso_timestamps() {
        let ms = 1_700_005_000_123u64;
        let iso = ms_iso(ms);
        assert_eq!(iso_ms_value(&iso), ms);
        assert_eq!(iso_ms_value("not a time"), 0);
        let other = iso_ms_value("2026-12-19T01:02:03.000Z");
        assert!(other > 0);
        assert_eq!(ms_iso(other), "2026-12-19T01:02:03.000Z");
    }
}
