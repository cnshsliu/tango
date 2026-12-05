//! Stateless JSON-line driver over the Rust session store, for cross-implementation parity:
//! parity/interop-session.mjs writes with TS, reads/writes with this, and compares projections.
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use tango_core::session::SessionStore;

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let dir = PathBuf::from(req["dir"].as_str().unwrap_or(""));
        let id = req["id"].as_str().unwrap_or("").to_string();
        let res = match req["op"].as_str().unwrap_or("") {
            "create" => SessionStore::create(&dir, req["cwd"].as_str().unwrap_or(""), req["name"].as_str(), Some(&id), req["branch"].as_str(), None)
                .map(|s| json!({ "id": s.id })),
            "read" => SessionStore::open(&dir, &id).map(|s| {
                json!({
                    "messages": s.messages(),
                    "meta": s.meta(),
                    "lastModel": s.last_model(),
                    "count": s.message_count(),
                    "visibleKinds": s.visible_entries().iter().map(|e| e["kind"].clone()).collect::<Vec<_>>(),
                    "allVisible": s.all_visible_messages(),
                })
            }),
            "append" => SessionStore::open(&dir, &id).and_then(|mut s| s.append(req["entry"].clone()).map(|_| json!({ "ok": true }))),
            "compact" => SessionStore::open(&dir, &id).and_then(|mut s| s.compact(req["summary"].as_str().unwrap_or(""), req["keep"].as_u64().unwrap_or(0) as usize).map(|_| json!({ "ok": true }))),
            "rewind" => SessionStore::open(&dir, &id).and_then(|mut s| s.rewind_to(req["to"].as_u64().unwrap_or(0) as usize).map(|_| json!({ "ok": true }))),
            "list" => Ok(json!({ "sessions": SessionStore::list(&dir, req["includeEmpty"].as_bool().unwrap_or(false)) })),
            other => Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("bad op {other}"))),
        };
        let v = match res {
            Ok(v) => v,
            Err(e) => json!({ "error": e.to_string() }),
        };
        let _ = writeln!(out, "{}", serde_json::to_string(&v).unwrap());
    }
}
