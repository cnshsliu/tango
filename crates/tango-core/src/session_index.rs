//! Session index, overlay and trash: the storage layer behind the session manager.
//!
//! The sessions directory is still one append-only `<id>.jsonl` per session; the index here
//! is only a **cache** of what is in them (`<dir>/.index.json`) so listing a few thousand
//! sessions no longer reads half a gigabyte every time. It holds statistics and the topic,
//! never the conversation. Any inconsistency is repaired by rescanning, and
//! `rebuild()` throws it away and starts over; nothing here changes a session file.
//!
//! Overlay (`<dir>/overlay.json`) holds the manager's own marks — pinned, archived, tags —
//! next to the sessions rather than inside their history, so a rename of a tag never
//! appends to a transcript and an export of the log stays byte-identical.
//!
//! Trash (`<dir>/.trash/`) is where a delete goes first: `<id>.jsonl` moved there plus a
//! `manifest.json` of every operation, which is also what `undo_last` replays in reverse.

use crate::session::session_holds_content;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const INDEX_FILE: &str = ".index.json";
const OVERLAY_FILE: &str = "overlay.json";
const TRASH_DIR: &str = ".trash";
const INDEX_VERSION: u32 = 1;

pub fn index_path(dir: &Path) -> PathBuf {
    dir.join(INDEX_FILE)
}

pub fn overlay_path(dir: &Path) -> PathBuf {
    dir.join(OVERLAY_FILE)
}

pub fn trash_dir(dir: &Path) -> PathBuf {
    dir.join(TRASH_DIR)
}

/// `7d`, `7d`, `7` → 7 (days). `0d` → 0. Anything else → None.
pub fn parse_days(s: &str) -> Option<u64> {
    let t = s.trim().to_ascii_lowercase();
    let n = t.strip_suffix('d').unwrap_or(&t);
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    n.parse::<u64>().ok()
}

/// Milliseconds since the epoch of an ISO-8601 stamp (`…Z`, or with an offset).
pub fn ms_of_iso(s: &str) -> Option<i64> {
    let s = s.trim();
    let (body, offset_min) = if let Some(b) = s.strip_suffix('Z') {
        (b, 0i64)
    } else {
        (s, 0i64)
    };
    // split date and time
    let (date, rest) = body.split_once('T').or_else(|| body.split_once(' '))?;
    let mut d = date.split('-');
    let y: i64 = d.next()?.parse().ok()?;
    let mo: i64 = d.next()?.parse().ok()?;
    let da: i64 = d.next()?.parse().ok()?;
    // time with optional fractional seconds and optional ±HH:MM
    let mut time = rest;
    let mut off = offset_min;
    if let Some(pos) = time.rfind(['+', '-']) {
        let sign = if &time[pos..pos + 1] == "-" { -1 } else { 1 };
        let tz = &time[pos + 1..];
        let (hh, mm) = tz.split_once(':').unwrap_or((tz, "0"));
        off += sign * (hh.parse::<i64>().ok()? * 60 + mm.parse::<i64>().ok()?);
        time = &time[..pos];
    }
    let time = time.split('.').next().unwrap_or(time);
    let mut t = time.split(':');
    let hh: i64 = t.next()?.parse().ok()?;
    let mi: i64 = t.next()?.parse().ok()?;
    let ss: i64 = t.next().unwrap_or("0").parse().ok()?;
    // days since the epoch, civil-from-days
    let y_adj = if mo <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + hh * 3600 + mi * 60 + ss - off * 60;
    Some(secs * 1000)
}

/// Days since an ISO stamp (fractional), relative to `now_ms`. None when unparsable.
pub fn days_since(iso: &str, now_ms: i64) -> Option<f64> {
    let ms = ms_of_iso(iso)?;
    Some(((now_ms - ms) as f64 / 86_400_000.0).max(0.0))
}

/// Days since the session's last activity; falls back to createdAt. `None` if neither parses.
pub fn idle_days(summary: &Value, now_ms: i64) -> Option<f64> {
    let stamp = summary["lastActivityAt"]
        .as_str()
        .or_else(|| summary["createdAt"].as_str())?;
    days_since(stamp, now_ms)
}

/// Read one session file into its summary. Same reading rules as `SessionStore::list`: the
/// last `meta` line wins, the first user text is the topic, `messages` counts message lines,
/// content is any of the kinds `session_holds_content` names. Adds what the manager needs:
/// `lastActivityAt` (newest `ts` on any non-meta entry — a rename appends a meta line with
/// no `ts`, so renaming a session never makes it look used), token totals by model, health.
pub fn scan(path: &Path, id: &str) -> Option<Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut meta: Option<Value> = None;
    let mut messages = 0u64;
    let mut topic = String::new();
    let mut content = false;
    let mut last_ts: Option<String> = None;
    let mut torn = false;
    let mut tokens: Map<String, Value> = Map::new();
    let mut usage_by_model: Map<String, Value> = Map::new();
    let mut model_seen: Vec<String> = Vec::new();
    for line in raw.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(e) = serde_json::from_str::<Value>(line) else {
            torn = true;
            continue;
        };
        let kind = e["kind"].as_str().unwrap_or("");
        if kind == "meta" {
            meta = Some(e.clone());
        }
        if session_holds_content(kind) {
            content = true;
        }
        if let Some(ts) = e["ts"].as_str() {
            if kind != "meta" {
                match &last_ts {
                    Some(cur) if cur.as_str() >= ts => {}
                    _ => last_ts = Some(ts.to_string()),
                }
            }
        }
        if kind == "message" {
            messages += 1;
            if topic.is_empty() && e["message"]["role"] == "user" {
                if let Some(b) = e["message"]["content"]
                    .as_array()
                    .and_then(|a| a.iter().find(|b| b["type"] == "text"))
                {
                    let t = b["text"].as_str().unwrap_or("").trim();
                    if !t.is_empty() {
                        topic = t.chars().take(80).collect();
                    }
                }
            }
            if e["message"]["role"] == "assistant" && e["message"]["usage"].is_object() {
                let mid = e["message"]["model"]
                    .as_str()
                    .or_else(|| e["model"].as_str())
                    .unwrap_or("")
                    .to_string();
                if !mid.is_empty() && !model_seen.iter().any(|m| m == &mid) {
                    model_seen.push(mid.clone());
                }
                let u = &e["message"]["usage"];
                let by = usage_by_model
                    .entry(if mid.is_empty() { "?".into() } else { mid })
                    .or_insert_with(|| json!({"input":0u64,"output":0u64,"cacheRead":0u64,"cacheWrite":0u64}));
                for k in ["input", "output", "cacheRead", "cacheWrite"] {
                    let n = u[k].as_u64().unwrap_or(0);
                    by[k] = json!(by[k].as_u64().unwrap_or(0) + n);
                    let tot = tokens
                        .entry(k.to_string())
                        .or_insert_with(|| json!(0u64));
                    *tot = json!(tot.as_u64().unwrap_or(0) + n);
                }
            }
        }
    }
    let mut m = meta?;
    if m.get("id").and_then(Value::as_str).is_none() {
        m["id"] = json!(id);
    }
    m["messages"] = json!(messages);
    m["topic"] = json!(topic);
    m["content"] = json!(content);
    m["lastActivityAt"] = json!(last_ts);
    m["tokens"] = json!({
        "input": tokens.get("input").and_then(Value::as_u64).unwrap_or(0),
        "output": tokens.get("output").and_then(Value::as_u64).unwrap_or(0),
        "cacheRead": tokens.get("cacheRead").and_then(Value::as_u64).unwrap_or(0),
        "cacheWrite": tokens.get("cacheWrite").and_then(Value::as_u64).unwrap_or(0),
    });
    m["usageByModel"] = Value::Object(usage_by_model);
    m["models"] = json!(model_seen);
    m["health"] = json!(if torn { "torn" } else { "ok" });
    if let Ok(md) = std::fs::metadata(path) {
        m["mtimeMs"] = json!(md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0));
        m["size"] = json!(md.len());
        m["ino"] = json!(file_ino(&md));
    }
    Some(m)
}

#[cfg(unix)]
fn file_ino(md: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    md.ino()
}

#[cfg(not(unix))]
fn file_ino(_md: &std::fs::Metadata) -> u64 {
    0
}

struct Index {
    entries: Map<String, Value>,
    dirty: bool,
}

fn load_index(dir: &Path) -> Index {
    let mut entries = Map::new();
    if let Ok(raw) = std::fs::read_to_string(index_path(dir)) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            if v["version"].as_u64() == Some(INDEX_VERSION as u64) {
                if let Some(m) = v["entries"].as_object() {
                    entries = m.clone();
                }
            }
        }
    }
    Index {
        entries,
        dirty: false,
    }
}

fn save_index(dir: &Path, idx: &Index) {
    let body = json!({"version": INDEX_VERSION, "entries": Value::Object(idx.entries.clone())});
    let tmp = dir.join(format!("{INDEX_FILE}.tmp.{}", std::process::id()));
    if std::fs::write(&tmp, serde_json::to_string(&body).unwrap_or_default()).is_ok() {
        if std::fs::rename(&tmp, index_path(dir)).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Bring the index in line with the directory (stat every `.jsonl`, rescan the changed ones)
/// and return the summaries, newest `createdAt` first — the same order and the same rows as
/// `SessionStore::list(dir, include_empty)`, plus the derived fields.
///
/// A read-only directory never breaks the caller: the failure to write the index is ignored.
pub fn list(dir: &Path, include_empty: bool) -> Vec<Value> {
    let mut idx = load_index(dir);
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut seen: Vec<(String, PathBuf)> = Vec::new();
    for f in rd.flatten() {
        let name = f.file_name().to_string_lossy().to_string();
        if !name.ends_with(".jsonl") {
            continue;
        }
        seen.push((name.trim_end_matches(".jsonl").to_string(), f.path()));
    }
    // drop entries whose file is gone
    let keep: std::collections::HashSet<&str> = seen.iter().map(|(id, _)| id.as_str()).collect();
    let stale: Vec<String> = idx
        .entries
        .keys()
        .filter(|k| !keep.contains(k.as_str()))
        .cloned()
        .collect();
    for k in stale {
        idx.entries.remove(&k);
        idx.dirty = true;
    }
    for (id, path) in &seen {
        let md = std::fs::metadata(path).ok();
        let (mtime, size, ino) = match &md {
            Some(m) => (
                m.modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0),
                m.len() as i64,
                file_ino(m) as i64,
            ),
            None => (0, 0, 0),
        };
        let fresh = idx.entries.get(id).is_some_and(|e| {
            e["mtimeMs"].as_i64() == Some(mtime)
                && e["size"].as_i64() == Some(size)
                && e["ino"].as_i64() == Some(ino)
        });
        if fresh {
            continue;
        }
        match scan(path, id) {
            Some(s) => {
                idx.entries.insert(id.clone(), s);
            }
            None => {
                idx.entries.remove(id);
            }
        }
        idx.dirty = true;
    }
    if idx.dirty {
        save_index(dir, &idx);
    }
    let mut out: Vec<Value> = idx
        .entries
        .values()
        .filter(|s| include_empty || s["content"] == json!(true))
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        b["createdAt"]
            .as_str()
            .unwrap_or("")
            .cmp(a["createdAt"].as_str().unwrap_or(""))
    });
    out
}

/// Throw the index away and rescan every session file. Returns how many it now holds.
pub fn rebuild(dir: &Path) -> usize {
    let _ = std::fs::remove_file(index_path(dir));
    list(dir, true).len()
}

// ── overlay: pinned / archived / tags ───────────────────────────────────────────────

pub fn overlay(dir: &Path) -> Value {
    std::fs::read_to_string(overlay_path(dir))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({"pinned":{}, "archived":{}, "tags":{}}))
}

fn save_overlay(dir: &Path, v: &Value) -> Result<(), String> {
    let tmp = dir.join(format!("{OVERLAY_FILE}.tmp.{}", std::process::id()));
    let body = serde_json::to_string(v).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, overlay_path(dir)).map_err(|e| e.to_string())
}

/// Set (or with null/empty clear) one mark of a session. `key`: `pinned`, `archived`, `tags`.
/// `pinned`/`archived` take a bool (archived = true stamps the time); `tags` takes a list of
/// strings (deduplicated, trimmed, at most 16 tags of at most 24 chars each).
pub fn overlay_set(dir: &Path, id: &str, key: &str, value: Value) -> Result<Value, String> {
    let mut ov = overlay(dir);
    if !ov[key].is_object() {
        ov[key] = json!({});
    }
    match key {
        "pinned" | "archived" => {
            let on = match &value {
                Value::Bool(b) => *b,
                Value::Null => false,
                _ => return Err(format!("{key}: expected true or false")),
            };
            if on {
                if key == "archived" {
                    ov[key][id] = json!(crate::session::iso_of(SystemTime::now()));
                } else {
                    ov[key][id] = json!(true);
                }
            } else if let Some(m) = ov[key].as_object_mut() {
                m.remove(id);
            }
            save_overlay(dir, &ov)?;
            Ok(json!({key: on}))
        }
        "tags" => {
            let mut tags: Vec<String> = Vec::new();
            for t in value.as_array().cloned().unwrap_or_default() {
                let t = crate::jsstr::trim(t.as_str().unwrap_or("")).to_string();
                if t.is_empty() || tags.iter().any(|x| x == &t) {
                    continue;
                }
                if t.chars().count() > 24 {
                    return Err(format!("tag too long (max 24 characters): \"{t}\""));
                }
                if tags.len() >= 16 {
                    return Err("at most 16 tags on one session".into());
                }
                tags.push(t);
            }
            if tags.is_empty() {
                if let Some(m) = ov["tags"].as_object_mut() {
                    m.remove(id);
                }
            } else {
                ov["tags"][id] = json!(tags);
            }
            save_overlay(dir, &ov)?;
            Ok(json!({"tags": tags}))
        }
        other => Err(format!(
            "overlay: unknown key \"{other}\" (pinned | archived | tags)"
        )),
    }
}

/// Copy the overlay marks onto a summary (what the list rows and detail carry).
pub fn with_overlay(mut summary: Value, ov: &Value) -> Value {
    let id = summary["id"].as_str().unwrap_or("").to_string();
    summary["pinned"] = json!(ov["pinned"].get(&id).is_some_and(|v| v != &Value::Null));
    summary["archived"] = json!(ov["archived"].get(&id).is_some_and(|v| v != &Value::Null));
    summary["tags"] = ov["tags"]
        .get(&id)
        .cloned()
        .unwrap_or_else(|| json!([]));
    summary
}

// ── trash: soft delete + manifest + undo ─────────────────────────────────────────────

fn manifest_path(dir: &Path) -> PathBuf {
    trash_dir(dir).join("manifest.json")
}

/// Operations recorded in the trash manifest, oldest first.
pub fn trash_ops(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(manifest_path(dir))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v["ops"].as_array().cloned())
        .unwrap_or_default()
}

fn save_ops(dir: &Path, ops: &[Value]) -> Result<(), String> {
    std::fs::create_dir_all(trash_dir(dir)).map_err(|e| e.to_string())?;
    let body = json!({"version": 1, "ops": ops});
    let tmp = trash_dir(dir).join(format!("manifest.json.tmp.{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string(&body).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, manifest_path(dir)).map_err(|e| e.to_string())
}

fn file_bytes(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn session_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.jsonl"))
}

/// Move sessions into the trash. Each file goes to `<dir>/.trash/<id>.jsonl`; the operation
/// (with sizes) is appended to the manifest so `undo_last` can put them back. Ids whose
/// file is missing are skipped, not an error.
pub fn trash(dir: &Path, ids: &[String]) -> Result<Value, String> {
    std::fs::create_dir_all(trash_dir(dir)).map_err(|e| e.to_string())?;
    let mut moved: Vec<Value> = Vec::new();
    let mut bytes = 0u64;
    for id in ids {
        let from = session_path(dir, id);
        if !from.is_file() {
            continue;
        }
        let b = file_bytes(&from);
        let to = trash_dir(dir).join(format!("{id}.jsonl"));
        std::fs::rename(&from, &to).map_err(|e| format!("trash {id}: {e}"))?;
        bytes += b;
        moved.push(json!({"id": id, "bytes": b}));
    }
    if moved.is_empty() {
        return Ok(json!({"op": "trash", "moved": 0, "bytes": 0}));
    }
    let mut ops = trash_ops(dir);
    let at = crate::session::iso_of(SystemTime::now());
    ops.push(json!({"op": "trash", "at": at, "ids": moved, "bytes": bytes}));
    save_ops(dir, &ops)?;
    Ok(json!({"op": "trash", "at": at, "moved": moved.len(), "bytes": bytes}))
}

/// Record an archive/unarchive operation so `undo_last` can flip the marks back.
pub fn record_archive(dir: &Path, before: &[(String, bool)]) -> Result<(), String> {
    if before.is_empty() {
        return Ok(());
    }
    let mut ops = trash_ops(dir);
    let ids: Vec<Value> = before
        .iter()
        .map(|(id, was)| json!({"id": id, "was": was}))
        .collect();
    ops.push(json!({"op": "archive", "at": crate::session::iso_of(SystemTime::now()), "ids": ids}));
    save_ops(dir, &ops)
}

/// What sits in the trash right now: one entry per file, with its id, size and trash time.
pub fn trash_list(dir: &Path) -> Vec<Value> {
    let mut out = crate::session::SessionStore::list(&trash_dir(dir), false)
        .into_iter()
        .map(|s| {
            let id = s["id"].as_str().unwrap_or("").to_string();
            let deleted = trash_ops(dir)
                .iter()
                .rev()
                .find(|o| {
                    o["op"] == "trash"
                        && o["ids"]
                            .as_array()
                            .is_some_and(|a| a.iter().any(|x| x["id"] == id.as_str()))
                })
                .map(|o| o["at"].clone())
                .unwrap_or(Value::Null);
            let mut s = s;
            s["trashedAt"] = deleted;
            s
        })
        .collect::<Vec<_>>();
    out.sort_by(|a, b| {
        b["trashedAt"]
            .as_str()
            .unwrap_or("")
            .cmp(a["trashedAt"].as_str().unwrap_or(""))
    });
    out
}

/// Take back the last recorded operation. Trash → the files return to the sessions
/// directory; archive → the marks go back to what they were. Returns what was undone, or
/// `{"op": null}` when there is nothing to undo.
pub fn undo_last(dir: &Path) -> Result<Value, String> {
    let mut ops = trash_ops(dir);
    let Some(last) = ops.pop() else {
        return Ok(json!({"op": null}));
    };
    match last["op"].as_str().unwrap_or("") {
        "trash" => {
            let mut restored = 0usize;
            for e in last["ids"].as_array().cloned().unwrap_or_default() {
                let Some(id) = e["id"].as_str() else { continue };
                let from = trash_dir(dir).join(format!("{id}.jsonl"));
                let to = session_path(dir, id);
                if from.is_file() && !to.exists() && std::fs::rename(&from, &to).is_ok() {
                    restored += 1;
                }
            }
            save_ops(dir, &ops)?;
            Ok(json!({"op": "trash", "restored": restored}))
        }
        "archive" => {
            let mut ov = overlay(dir);
            for e in last["ids"].as_array().cloned().unwrap_or_default() {
                let Some(id) = e["id"].as_str() else { continue };
                if e["was"] == json!(true) {
                    ov["archived"][id] = json!(crate::session::iso_of(SystemTime::now()));
                } else if let Some(m) = ov["archived"].as_object_mut() {
                    m.remove(id);
                }
            }
            save_overlay(dir, &ov)?;
            save_ops(dir, &ops)?;
            Ok(json!({"op": "archive", "restored": last["ids"].as_array().map(|a| a.len()).unwrap_or(0)}))
        }
        "purge" => Ok(json!({"op": "purge", "restored": 0})),
        other => Err(format!("undo: unknown op \"{other}\"")),
    }
}

/// How long a trashed session is kept before the automatic cleanup deletes it
/// (`trashRetentionDays` in `config.json`; 0 = keep forever).
pub const TRASH_RETENTION_DAYS: u64 = 30;

/// `trashRetentionDays` from `config.json` (default [`TRASH_RETENTION_DAYS`]).
pub fn trash_retention_days() -> u64 {
    let cfg = crate::config::load_config();
    match cfg.get("trashRetentionDays").and_then(Value::as_u64) {
        Some(n) => n,
        None => TRASH_RETENTION_DAYS,
    }
}

/// When each id still in the trash went in, from the manifest (newest `trash` op wins).
fn trash_times(dir: &Path) -> std::collections::HashMap<String, String> {
    let mut times = std::collections::HashMap::new();
    for op in trash_ops(dir) {
        if op["op"] != "trash" {
            continue;
        }
        let at = op["at"].as_str().unwrap_or("").to_string();
        for e in op["ids"].as_array().into_iter().flatten() {
            if let Some(id) = e["id"].as_str() {
                times.insert(id.to_string(), at.clone());
            }
        }
    }
    times
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Delete what has sat in the recycle bin for `retention_days` or more (0 = keep forever).
/// A trashed file's age comes from the manifest's `trash` op for it, falling back to the
/// file's mtime. The deleted ids are dropped from those ops and ops left empty are removed,
/// so a later `undo_last` never promises to restore a file that is gone; purge/archive ops
/// stay as they are. Returns `(removed, bytes)`.
pub fn purge_expired(dir: &Path, retention_days: u64) -> (usize, u64) {
    purge_expired_at(dir, now_ms(), retention_days)
}

/// The trash files whose age has reached `retention_days` — `(id, path, bytes, days)`.
fn expired_entries(dir: &Path, now_ms: i64, retention_days: u64) -> Vec<(String, std::path::PathBuf, u64, f64)> {
    if retention_days == 0 {
        return Vec::new();
    }
    let Ok(rd) = std::fs::read_dir(trash_dir(dir)) else {
        return Vec::new();
    };
    let times = trash_times(dir);
    let mut out = Vec::new();
    for f in rd.flatten() {
        let name = f.file_name().to_string_lossy().to_string();
        let Some(id) = name.strip_suffix(".jsonl") else {
            continue;
        };
        let stamp = match times.get(id) {
            Some(t) => t.clone(),
            None => {
                let ms = f
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(now_ms);
                crate::session::iso_of(UNIX_EPOCH + std::time::Duration::from_millis(ms.max(0) as u64))
            }
        };
        if let Some(days) = days_since(&stamp, now_ms).filter(|d| *d >= retention_days as f64) {
            out.push((id.to_string(), f.path(), file_bytes(&f.path()), days));
        }
    }
    out.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
    out
}

/// What the recycle bin's retention would remove right now (the dry-run list for the
/// cleanup panel and `sessions purge --expired`).
pub fn trash_expired(dir: &Path, now_ms: i64, retention_days: u64) -> Vec<Value> {
    expired_entries(dir, now_ms, retention_days)
        .into_iter()
        .map(|(id, _, bytes, days)| {
            json!({"id": id, "bytes": bytes, "days": (days * 10.0).round() / 10.0})
        })
        .collect()
}

pub fn purge_expired_at(dir: &Path, now_ms: i64, retention_days: u64) -> (usize, u64) {
    let gone = expired_entries(dir, now_ms, retention_days);
    let mut removed: Vec<String> = Vec::new();
    let mut bytes = 0u64;
    for (id, path, b, _) in gone {
        if std::fs::remove_file(&path).is_ok() {
            bytes += b;
            removed.push(id);
        }
    }
    if removed.is_empty() {
        return (0, 0);
    }
    // keep the manifest honest: the gone ids leave their trash ops, empty ops disappear
    let ops = trash_ops(dir);
    let mut kept_ops = Vec::with_capacity(ops.len());
    for mut op in ops {
        if op["op"] == "trash" {
            if let Some(arr) = op["ids"].as_array_mut() {
                arr.retain(|e| {
                    e["id"]
                        .as_str()
                        .is_none_or(|id| !removed.iter().any(|r| r == id))
                });
            }
            if op["ids"].as_array().is_none_or(|a| a.is_empty()) {
                continue;
            }
        }
        kept_ops.push(op);
    }
    let _ = save_ops(dir, &kept_ops);
    (removed.len(), bytes)
}

/// Permanently delete files in the trash (by id). Missing files are skipped. The purge
/// is recorded in the manifest (audit), so a following `undo_last` knows it cannot help.
pub fn purge_trash(dir: &Path, ids: &[String]) -> Result<(usize, u64), String> {
    let (mut n, mut bytes) = (0usize, 0u64);
    let mut gone: Vec<Value> = Vec::new();
    for id in ids {
        let p = trash_dir(dir).join(format!("{id}.jsonl"));
        if p.is_file() {
            let b = file_bytes(&p);
            std::fs::remove_file(&p).map_err(|e| format!("purge {id}: {e}"))?;
            n += 1;
            bytes += b;
            gone.push(json!({"id": id, "bytes": b}));
        }
    }
    if !gone.is_empty() {
        let mut ops = trash_ops(dir);
        ops.push(json!({"op": "purge", "at": crate::session::iso_of(SystemTime::now()), "ids": gone, "bytes": bytes}));
        save_ops(dir, &ops)?;
    }
    Ok((n, bytes))
}

/// Permanently delete live sessions (by id).
pub fn purge_sessions(dir: &Path, ids: &[String]) -> Result<(usize, u64), String> {
    let (mut n, mut bytes) = (0usize, 0u64);
    let mut gone: Vec<Value> = Vec::new();
    for id in ids {
        let p = session_path(dir, id);
        if p.is_file() {
            let b = file_bytes(&p);
            std::fs::remove_file(&p).map_err(|e| format!("purge {id}: {e}"))?;
            n += 1;
            bytes += b;
            gone.push(json!({"id": id, "bytes": b}));
        }
    }
    if !gone.is_empty() {
        let mut ops = trash_ops(dir);
        ops.push(json!({"op": "purge", "at": crate::session::iso_of(SystemTime::now()), "ids": gone, "bytes": bytes}));
        save_ops(dir, &ops)?;
    }
    Ok((n, bytes))
}

// ── bulk selection with guard rails ───────────────────────────────────────────────────

/// Whether a goal file says the session is still working toward something (text non-empty).
pub fn has_goal(goal_file: &Path) -> bool {
    std::fs::read_to_string(goal_file)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v["text"].as_str().map(|t| !t.trim().is_empty()))
        .unwrap_or(false)
}

/// Split candidates into (actionable, excluded counts by reason). Never returned for bulk
/// deletion: the current session, live sessions, pinned sessions, sessions with a goal, and —
/// when `keep_latest` — the newest one per cwd. `excluded` is `[(reason, count)]` in that order.
pub fn guard(
    candidates: &[Value],
    current: Option<&str>,
    live: &[String],
    keep_latest: bool,
) -> (Vec<Value>, Vec<(String, usize)>) {
    let goals = crate::paths::tango_dir().join("goal");
    // newest createdAt per cwd, among all candidates (a pinned newest session still
    // protects its project's slot)
    let mut newest_id: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    for c in candidates {
        let cwd = c["cwd"].as_str().unwrap_or("").to_string();
        let created = c["createdAt"].as_str().unwrap_or("").to_string();
        let id = c["id"].as_str().unwrap_or("").to_string();
        match newest_id.get(&cwd) {
            Some((best, _)) if best.as_str() >= created.as_str() => {}
            _ => {
                newest_id.insert(cwd, (created, id));
            }
        }
    }
    let mut kept = Vec::new();
    let mut reasons = [("current", 0usize), ("live", 0), ("pinned", 0), ("goal", 0), ("latest", 0)];
    for c in candidates {
        let id = c["id"].as_str().unwrap_or("");
        let cwd = c["cwd"].as_str().unwrap_or("");
        let reason = if current == Some(id) {
            Some(0)
        } else if live.iter().any(|l| l == id) {
            Some(1)
        } else if c["pinned"] == json!(true) {
            Some(2)
        } else if has_goal(&goals.join(format!("{id}.json"))) {
            Some(3)
        } else if keep_latest
            && newest_id.get(cwd).is_some_and(|(_, newest)| newest == id)
        {
            Some(4)
        } else {
            None
        };
        match reason {
            Some(i) => reasons[i].1 += 1,
            None => kept.push(c.clone()),
        }
    }
    let excluded = reasons
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .map(|(r, n)| (r.to_string(), n))
        .collect();
    (kept, excluded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionStore;
    use serde_json::json;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tango-sidx-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn make(dir: &Path, id: &str, cwd: &str, created: &str) -> SessionStore {
        let mut s = SessionStore::create(dir, cwd, None, Some(id), None, None).unwrap();
        // pin createdAt so ordering is deterministic
        let mut e = s.meta().unwrap();
        e["createdAt"] = json!(created);
        // rewrite the file with the fixed meta
        std::fs::write(
            dir.join(format!("{id}.jsonl")),
            serde_json::to_string(&e).unwrap() + "\n",
        )
        .unwrap();
        s.append_message(
            json!({"role":"user","content":[{"type":"text","text":format!("topic {id}")}]}),
            None,
        )
        .unwrap();
        s
    }

    #[test]
    fn iso_parsing_matches_unix() {
        assert_eq!(ms_of_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(ms_of_iso("2026-12-20T00:00:00Z").unwrap() / 1000, 1797724800);
        // with offset: 08:00+08:00 is midnight UTC
        assert_eq!(
            ms_of_iso("2026-12-20T08:00:00+08:00"),
            ms_of_iso("2026-12-20T00:00:00Z")
        );
        assert!(ms_of_iso("not a date").is_none());
    }

    #[test]
    fn parse_days_accepts_n_and_nd() {
        assert_eq!(parse_days("7d"), Some(7));
        assert_eq!(parse_days("7"), Some(7));
        assert_eq!(parse_days("0d"), Some(0));
        assert_eq!(parse_days("d"), None);
        assert_eq!(parse_days("-1d"), None);
        assert_eq!(parse_days("week"), None);
    }

    #[test]
    fn index_matches_a_full_scan_and_refreshes_on_change() {
        let dir = tmp("match");
        let mut a = make(&dir, "aaaaaaaa-0000-0000-0000-000000000001", "/a", "2026-01-02T00:00:00Z");
        make(&dir, "bbbbbbbb-0000-0000-0000-000000000002", "/b", "2026-01-01T00:00:00Z");
        let fast = list(&dir, false);
        assert_eq!(fast.len(), 2);
        assert_eq!(fast[0]["id"], "aaaaaaaa-0000-0000-0000-000000000001");
        assert_eq!(fast[0]["topic"], "topic aaaaaaaa-0000-0000-0000-000000000001");
        assert_eq!(fast[0]["lastActivityAt"].as_str().is_some(), true);
        // append to one session: the index must pick it up by stat alone
        a.append_message(
            json!({"role":"assistant","model":"m/x","usage":{"input":10,"output":5,"cacheRead":2},
                   "content":[{"type":"text","text":"hi"}]}),
            None,
        )
        .unwrap();
        let fast = list(&dir, false);
        let row = fast.iter().find(|r| r["id"] == "aaaaaaaa-0000-0000-0000-000000000001").unwrap();
        assert_eq!(row["messages"], 2);
        assert_eq!(row["tokens"]["input"], 10);
        assert_eq!(row["tokens"]["cacheRead"], 2);
        assert_eq!(row["usageByModel"]["m/x"]["output"], 5);
        // rebuild gives the same rows
        let rebuilt = rebuild(&dir);
        assert_eq!(rebuilt, 2);
        assert_eq!(list(&dir, false).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_does_not_count_as_activity() {
        let dir = tmp("rename");
        let mut s = make(&dir, "cccccccc-0000-0000-0000-000000000003", "/c", "2026-01-01T00:00:00Z");
        let before = list(&dir, false)[0]["lastActivityAt"].clone();
        s.rename("renamed").unwrap();
        let after = list(&dir, false)[0]["lastActivityAt"].clone();
        assert_eq!(before, after, "a meta-only line has no ts and is not activity");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_pins_archives_tags() {
        let dir = tmp("overlay");
        make(&dir, "dddddddd-0000-0000-0000-000000000004", "/d", "2026-01-01T00:00:00Z");
        overlay_set(&dir, "dddddddd-0000-0000-0000-000000000004", "pinned", json!(true)).unwrap();
        overlay_set(&dir, "dddddddd-0000-0000-0000-000000000004", "archived", json!(true)).unwrap();
        overlay_set(
            &dir,
            "dddddddd-0000-0000-0000-000000000004",
            "tags",
            json!(["tknet", "tknet", " api "]),
        )
        .unwrap();
        let ov = overlay(&dir);
        let row = with_overlay(list(&dir, false)[0].clone(), &ov);
        assert_eq!(row["pinned"], true);
        assert_eq!(row["archived"], true);
        assert_eq!(row["tags"], json!(["tknet", "api"]));
        overlay_set(&dir, "dddddddd-0000-0000-0000-000000000004", "pinned", json!(false)).unwrap();
        let row = with_overlay(list(&dir, false)[0].clone(), &overlay(&dir));
        assert_eq!(row["pinned"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trash_moves_restores_purges_and_undoes() {
        let dir = tmp("trash");
        make(&dir, "eeeeeeee-0000-0000-0000-000000000005", "/e", "2026-01-01T00:00:00Z");
        let id = "eeeeeeee-0000-0000-0000-000000000005".to_string();
        let r = trash(&dir, &[id.clone()]).unwrap();
        assert_eq!(r["moved"], 1);
        assert!(list(&dir, false).is_empty());
        assert_eq!(trash_list(&dir).len(), 1);
        // undo puts the file back
        let u = undo_last(&dir).unwrap();
        assert_eq!(u["restored"], 1);
        assert_eq!(list(&dir, false).len(), 1);
        // trash again, then purge
        trash(&dir, &[id.clone()]).unwrap();
        let (n, _b) = purge_trash(&dir, &[id.clone()]).unwrap();
        assert_eq!(n, 1);
        assert!(trash_list(&dir).is_empty());
        // the purge is the last op: undo says so instead of resurrecting anything
        assert_eq!(undo_last(&dir).unwrap()["op"], "purge");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trash_retention_purges_only_what_expired_and_keeps_undo_honest() {
        let dir = tmp("retention");
        let old_id = "11111111-0000-4000-8000-000000000001".to_string();
        let new_id = "22222222-0000-4000-8000-000000000002".to_string();
        make(&dir, &old_id, "/a", "2026-01-01T00:00:00Z");
        make(&dir, &new_id, "/b", "2026-01-01T00:00:00Z");
        trash(&dir, &[old_id.clone(), new_id.clone()]).unwrap();
        // age the trash op: the manifest says both went in 40 days ago
        let mut ops = trash_ops(&dir);
        let old_at = crate::session::iso_of(
            std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 86_400),
        );
        ops[0]["at"] = json!(old_at);
        save_ops(&dir, &ops).unwrap();
        // 60-day retention keeps everything; 30-day removes both
        assert_eq!(purge_expired(&dir, 60), (0, 0));
        assert_eq!(trash_list(&dir).len(), 2);
        let (n, _b) = purge_expired(&dir, 30);
        assert_eq!(n, 2);
        assert!(trash_list(&dir).is_empty());
        assert!(trash_ops(&dir).iter().all(|o| o["op"] != "trash"), "the emptied op is gone");
        // nothing left for undo to claim
        assert_eq!(undo_last(&dir).unwrap()["op"], Value::Null);

        // a second pair: one old, one fresh -> only the old one goes
        let old_id2 = "33333333-0000-4000-8000-000000000003".to_string();
        make(&dir, &old_id2, "/c", "2026-01-01T00:00:00Z");
        trash(&dir, &[old_id2.clone()]).unwrap();
        let mut ops = trash_ops(&dir);
        let last = ops.last_mut().unwrap();
        *last = json!({"op": "trash", "at": old_at, "ids": [{"id": old_id2, "bytes": 1}], "bytes": 1});
        save_ops(&dir, &ops).unwrap();
        make(&dir, &new_id, "/d", "2026-01-01T00:00:00Z");
        trash(&dir, &[new_id.clone()]).unwrap();
        let (removed, _bytes) = purge_expired(&dir, 30);
        assert_eq!(removed, 1);
        assert_eq!(trash_list(&dir).len(), 1);
        assert_eq!(trash_list(&dir)[0]["id"], new_id.as_str());
        // an older, newer trash op still points at the surviving id: undo restores it
        assert_eq!(undo_last(&dir).unwrap()["restored"], 1);
        assert!(dir.join(format!("{new_id}.jsonl")).exists());
        // 0 days = keep forever
        trash(&dir, &[new_id.clone()]).unwrap();
        assert_eq!(purge_expired(&dir, 0), (0, 0));
        assert_eq!(trash_list(&dir).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_undo_restores_marks() {
        let dir = tmp("archundo");
        make(&dir, "ffffffff-0000-0000-0000-000000000006", "/f", "2026-01-01T00:00:00Z");
        let id = "ffffffff-0000-0000-0000-000000000006";
        overlay_set(&dir, id, "archived", json!(true)).unwrap();
        record_archive(&dir, &[(id.to_string(), false)]).unwrap();
        assert_eq!(overlay(&dir)["archived"][id] != Value::Null, true);
        undo_last(&dir).unwrap();
        assert!(overlay(&dir)["archived"].get(id).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guard_excludes_current_live_pinned_and_latest() {
        let dir = tmp("guard");
        let rows = vec![
            json!({"id":"cur","cwd":"/w","createdAt":"2026-01-04T00:00:00Z","pinned":false}),
            json!({"id":"live","cwd":"/w","createdAt":"2026-01-03T00:00:00Z","pinned":false}),
            json!({"id":"pin","cwd":"/p","createdAt":"2026-01-06T00:00:00Z","pinned":true}),
            json!({"id":"old1","cwd":"/w","createdAt":"2026-01-01T00:00:00Z","pinned":false}),
            json!({"id":"newest-x","cwd":"/x","createdAt":"2026-01-05T00:00:00Z","pinned":false}),
            json!({"id":"old-x","cwd":"/x","createdAt":"2026-01-01T00:00:00Z","pinned":false}),
            json!({"id":"newest-y","cwd":"/y","createdAt":"2026-01-02T00:00:00Z","pinned":false}),
            json!({"id":"old2","cwd":"/y","createdAt":"2026-01-01T00:00:00Z","pinned":false}),
        ];
        let (kept, excluded) = guard(&rows, Some("cur"), &["live".to_string()], true);
        let ids: Vec<&str> = kept.iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["old1", "old-x", "old2"]);
        let ex: std::collections::HashMap<String, usize> = excluded.into_iter().collect();
        assert_eq!(ex.get("current"), Some(&1));
        assert_eq!(ex.get("live"), Some(&1));
        assert_eq!(ex.get("pinned"), Some(&1));
        assert_eq!(ex.get("latest"), Some(&2));
        // without keep_latest the newest ones are eligible
        let (kept, _) = guard(&rows, None, &[], false);
        assert!(kept.iter().any(|r| r["id"] == "newest-y"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
