//! JSON-line driver for cross-session inbox parity (parity/interop-collab.mjs).
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use tango_core::collab;
use tango_core::session::SessionStore;

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let now = req["now"].as_u64().unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        });
        let v = match req["op"].as_str().unwrap_or("") {
            "queue_handoff" => collab::queue_handoff(
                req["target"].as_str().unwrap_or(""),
                req["from"].as_str().unwrap_or(""),
                req["summary"].as_str().unwrap_or(""),
                req["via"].as_str(),
                req["wake"].as_bool(),
                req["depth"].as_u64().map(|x| x as u32),
            )
            .map(|q| json!({ "queueId": q }))
            .unwrap_or_else(|e| json!({ "error": e.to_string() })),
            "queue_mail" => collab::send_mail(
                req["target"].as_str().unwrap_or(""),
                req["from"].as_str().unwrap_or(""),
                req["text"].as_str().unwrap_or(""),
                req["wake"].as_bool(),
                req["depth"].as_u64().map(|x| x as u32),
            )
            .map(|_| json!({ "ok": true }))
            .unwrap_or_else(|e| json!({ "error": e.to_string() })),
            "drain_handoff" | "drain_mail" => {
                let dir = PathBuf::from(req["dir"].as_str().unwrap_or(""));
                match SessionStore::open(&dir, req["id"].as_str().unwrap_or("")) {
                    Ok(mut s) => {
                        let r = if req["op"] == "drain_handoff" {
                            collab::drain_handoffs(&mut s, now)
                        } else {
                            collab::drain_mail(&mut s, now)
                        };
                        json!({ "merged": r.merged.len(), "expired": r.expired.len(), "messages": s.messages() })
                    }
                    Err(e) => json!({ "error": e.to_string() }),
                }
            }
            "list_handoffs" => json!({ "items": collab::list_handoffs(now) }),
            "list_mail" => json!({ "items": collab::list_mail(now) }),
            "cancel" => match collab::cancel_handoff(req["ref"].as_str().unwrap_or("")) {
                Ok(h) => json!({ "queueId": h["queueId"], "target": h["target"] }),
                Err(e) => json!({ "error": e }),
            },
            "purge" => json!({ "gone": collab::purge_expired_handoffs(now).len() }),
            other => json!({ "error": format!("bad op {other}") }),
        };
        let _ = writeln!(out, "{}", serde_json::to_string(&v).unwrap());
    }
}
