//! Cross-session inboxes: /handoff briefs and /send mail. Queue files under
//! ~/.tango/{handoffs,messages}/<target>/, claimed by rename so two owners never double-merge.
//! Mirrors src/core/handoff.ts + src/core/mail.ts.
use crate::fs_retry::rename_retry;
use crate::paths::tango_dir;
use crate::session::SessionStore;
use serde_json::{json, Value};
use std::path::PathBuf;

pub const HANDOFF_TTL_MS: u64 = 7 * 24 * 3600 * 1000;
pub const MAIL_TTL_MS: u64 = 7 * 24 * 3600 * 1000;
pub const MAIL_MAX_CHARS: usize = 4000;

pub fn handoff_inbox(target: &str) -> PathBuf {
    tango_dir().join("handoffs").join(target)
}
pub fn mail_inbox(target: &str) -> PathBuf {
    tango_dir().join("messages").join(target)
}

fn queue_id_of(file: &str) -> String {
    file.trim_end_matches(".json")
        .split('-')
        .skip(1)
        .collect::<Vec<_>>()
        .join("-")
}

fn expired_at(v: &Value, now: u64) -> bool {
    let at = crate::liveness::parse_iso_ms(v["queuedAt"].as_str().unwrap_or("")).unwrap_or(0.0);
    now as f64 - at > HANDOFF_TTL_MS as f64
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn queue_file(dir: &PathBuf, body: &Value) -> std::io::Result<String> {
    std::fs::create_dir_all(dir)?;
    let queue_id: String = uuid8();
    let name = format!("{}-{queue_id}", now_ms());
    let tmp = dir.join(format!("{name}.tmp"));
    std::fs::write(&tmp, serde_json::to_string(body).unwrap())?;
    rename_retry(&tmp, &dir.join(format!("{name}.json")))?;
    Ok(queue_id)
}

fn uuid8() -> String {
    let mut b = [0u8; 4];
    #[cfg(unix)]
    {
        use std::io::Read;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            let _ = f.read_exact(&mut b);
        }
    }
    if b.iter().all(|x| *x == 0) {
        let n = now_ms() as u32;
        b = n.to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn queue_handoff(
    target: &str,
    from: &str,
    summary: &str,
    via: Option<&str>,
    wake: Option<bool>,
    depth: Option<u32>,
) -> std::io::Result<String> {
    let mut body = json!({ "from": from, "summary": summary, "queuedAt": crate::session::iso_of(std::time::SystemTime::now()) });
    if let Some(v) = via {
        body["via"] = json!(v);
    }
    if let Some(w) = wake {
        body["wake"] = json!(w);
    }
    if let Some(d) = depth {
        body["depth"] = json!(d);
    }
    queue_file(&handoff_inbox(target), &body)
}

pub fn send_mail(
    target: &str,
    from: &str,
    text: &str,
    wake: Option<bool>,
    depth: Option<u32>,
) -> std::io::Result<()> {
    let mut body = json!({ "from": from, "text": text, "queuedAt": crate::session::iso_of(std::time::SystemTime::now()) });
    if let Some(w) = wake {
        body["wake"] = json!(w);
    }
    if let Some(d) = depth {
        body["depth"] = json!(d);
    }
    queue_file(&mail_inbox(target), &body)?;
    Ok(())
}

pub struct DrainResult {
    pub merged: Vec<Value>,
    pub expired: Vec<Value>,
}

fn drain(dir: &PathBuf, now: u64, ttl: u64, mut apply: impl FnMut(&Value)) -> DrainResult {
    let mut res = DrainResult {
        merged: Vec::new(),
        expired: Vec::new(),
    };
    let Ok(rd) = std::fs::read_dir(dir) else {
        return res;
    };
    let mut files: Vec<String> = rd
        .flatten()
        .map(|f| f.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".json"))
        .collect();
    files.sort();
    for f in files {
        let path = dir.join(&f);
        let claimed = dir.join(f.replace(".json", ".claimed"));
        if rename_retry(&path, &claimed).is_err() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&claimed) else {
            let _ = rename_retry(&claimed, &path);
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            let _ = rename_retry(&claimed, &path);
            continue;
        };
        let at = crate::liveness::parse_iso_ms(v["queuedAt"].as_str().unwrap_or("")).unwrap_or(0.0);
        if now as f64 - at > ttl as f64 {
            res.expired.push(v);
        } else {
            apply(&v);
            res.merged.push(v);
        }
        let _ = std::fs::remove_file(&claimed);
    }
    res
}

pub fn drain_handoffs(store: &mut SessionStore, now: u64) -> DrainResult {
    let dir = handoff_inbox(&store.id);
    let mut adds: Vec<(String, String, String, Option<bool>, Option<u32>)> = Vec::new();
    let res = drain(&dir, now, HANDOFF_TTL_MS, |v| {
        adds.push((
            v["from"].as_str().unwrap_or("").to_string(),
            v["summary"].as_str().unwrap_or("").to_string(),
            v["via"].as_str().unwrap_or("handoff").to_string(),
            v["wake"].as_bool(),
            v["depth"].as_u64().map(|x| x as u32),
        ));
    });
    for (from, summary, via, wake, depth) in adds {
        let _ = store.add_handoff(&from, &summary, &via, wake, depth);
    }
    res
}

pub fn drain_mail(store: &mut SessionStore, now: u64) -> DrainResult {
    let dir = mail_inbox(&store.id);
    let mut adds: Vec<(String, String, Option<bool>, Option<u32>)> = Vec::new();
    let res = drain(&dir, now, MAIL_TTL_MS, |v| {
        let text: String = v["text"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(MAIL_MAX_CHARS)
            .collect();
        adds.push((
            v["from"].as_str().unwrap_or("").to_string(),
            text,
            v["wake"].as_bool(),
            v["depth"].as_u64().map(|x| x as u32),
        ));
    });
    for (from, text, wake, depth) in adds {
        let _ = store.add_mail(&from, &text, wake, depth);
    }
    res
}

pub fn list_handoffs(now: u64) -> Vec<Value> {
    list_inbox(&tango_dir().join("handoffs"), now, true)
}
pub fn list_mail(now: u64) -> Vec<Value> {
    list_inbox(&tango_dir().join("messages"), now, false)
}

fn list_inbox(root: &PathBuf, now: u64, mark_expired: bool) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else {
        return out;
    };
    for target in rd.flatten() {
        let tname = target.file_name().to_string_lossy().to_string();
        let Ok(files) = std::fs::read_dir(target.path()) else {
            continue;
        };
        for f in files.flatten() {
            let name = f.file_name().to_string_lossy().to_string();
            if !name.ends_with(".json") {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(f.path()) else {
                continue;
            };
            let Ok(mut v) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            v["queueId"] = json!(queue_id_of(&name));
            v["target"] = json!(tname);
            if mark_expired {
                v["expired"] = json!(expired_at(&v, now));
            } else if expired_at(&v, now) {
                continue;
            }
            out.push(v);
        }
    }
    out.sort_by(|a, b| {
        a["queuedAt"]
            .as_str()
            .unwrap_or("")
            .cmp(b["queuedAt"].as_str().unwrap_or(""))
    });
    out
}

pub fn purge_expired_handoffs(now: u64) -> Vec<Value> {
    let mut gone = Vec::new();
    for h in list_handoffs(now) {
        if h["expired"] != json!(true) {
            continue;
        }
        let dir = handoff_inbox(h["target"].as_str().unwrap_or(""));
        let suffix = format!("-{}.json", h["queueId"].as_str().unwrap_or(""));
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for f in rd.flatten() {
            let name = f.file_name().to_string_lossy().to_string();
            if name.ends_with(&suffix) && std::fs::remove_file(f.path()).is_ok() {
                gone.push(h.clone());
            }
        }
    }
    gone
}

pub fn cancel_handoff(reference: &str) -> Result<Value, String> {
    let hits: Vec<Value> = list_handoffs(now_ms())
        .into_iter()
        .filter(|h| h["queueId"].as_str().unwrap_or("").starts_with(reference))
        .collect();
    if hits.is_empty() {
        return Err(format!(
            "no queued handoff matches \"{reference}\" (already merged or cancelled?)"
        ));
    }
    if hits.len() > 1 {
        return Err(format!(
            "ambiguous \"{reference}\": {}",
            hits.iter()
                .map(|h| h["queueId"].as_str().unwrap_or(""))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let h = &hits[0];
    let dir = handoff_inbox(h["target"].as_str().unwrap_or(""));
    let suffix = format!("-{}.json", h["queueId"].as_str().unwrap_or(""));
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Err(format!("handoff {} was merged just now", h["queueId"]));
    };
    for f in rd.flatten() {
        let name = f.file_name().to_string_lossy().to_string();
        if name.ends_with(&suffix) {
            return std::fs::remove_file(f.path())
                .map(|_| h.clone())
                .map_err(|_| format!("handoff {} was merged just now", h["queueId"]));
        }
    }
    Err(format!("handoff {} was merged just now", h["queueId"]))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queue_drain_cancel_expire() {
        let dir = std::env::temp_dir().join(format!("tango-collab-rs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sessions")).unwrap();
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &dir);
        let mut store = SessionStore::create(
            &dir.join("sessions"),
            "/w",
            None,
            Some("99999999-9999-9999-9999-999999999999"),
            None,
            None,
        )
        .unwrap();
        let q = queue_handoff(&store.id, "from1", "brief", None, None, None).unwrap();
        send_mail(&store.id, "from2", "ping", None, None).unwrap();
        let dh = drain_handoffs(&mut store, now_ms());
        assert_eq!(dh.merged.len(), 1);
        let dm = drain_mail(&mut store, now_ms());
        assert_eq!(dm.merged.len(), 1);
        assert_eq!(store.all_messages().len(), 0);
        assert!(store.messages().iter().any(|m| m["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("<handoff from session from1>")));
        assert!(store.messages().iter().any(|m| m["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("<message from session from2")));
        // cancel + expiry
        let q2 = queue_handoff(&store.id, "from1", "brief2", None, None, None).unwrap();
        assert!(cancel_handoff(&q2[..4]).is_ok());
        let old = now_ms() - HANDOFF_TTL_MS - 1000;
        let iso =
            crate::session::iso_of(std::time::UNIX_EPOCH + std::time::Duration::from_millis(old));
        std::fs::create_dir_all(handoff_inbox(&store.id)).unwrap();
        std::fs::write(
            handoff_inbox(&store.id).join(format!("{old}-deadbeef.json")),
            serde_json::to_string(&json!({"from":"x","summary":"s","queuedAt":iso})).unwrap(),
        )
        .unwrap();
        assert_eq!(purge_expired_handoffs(now_ms()).len(), 1);
        let _ = q;
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// /handoff --full budget in tokens.
pub const FULL_COPY_TOKENS: usize = 40_000;

fn call_line(name: &str, input: &serde_json::Value) -> String {
    use crate::jsstr::*;
    let key = [
        "command",
        "path",
        "file_path",
        "pattern",
        "url",
        "query",
        "description",
        "name",
        "prompt",
    ]
    .iter()
    .filter_map(|k| input.get(*k).and_then(|v| v.as_str()))
    .find(|v| !trim(v).is_empty());
    let raw = match key {
        Some(k) => k.to_string(),
        None => {
            if input.is_null() {
                "{}".into()
            } else {
                serde_json::to_string(input).unwrap_or_default()
            }
        }
    };
    let arg = trim(&collapse_ws(&raw)).to_string();
    let arg = if len16(&arg) > 160 {
        take16(&arg, 159) + "…"
    } else {
        arg
    };
    format!("  → {name}: {arg}")
}

/// Port of fullTranscript (handoff.ts): the conversation as plain text, oldest turns dropped past budget.
pub fn full_transcript(messages: &[crate::types::Message], max_tokens: usize) -> String {
    use crate::jsstr::*;
    use crate::types::{ContentBlock as B, Role};
    let role = |r: Role| if r == Role::User { "user" } else { "assistant" };
    let render = |m: &crate::types::Message| -> Vec<String> {
        let mut out = Vec::new();
        for b in &m.content {
            match b {
                B::Text { text } if !trim(text).is_empty() => {
                    out.push(format!("{}: {}", role(m.role), trim(text)))
                }
                B::Image { .. } => out.push(format!("{}: [image]", role(m.role))),
                B::ToolCall { name, input, .. } => out.push(call_line(name, input)),
                _ => {}
            }
        }
        out
    };
    let starts_turn = |m: &crate::types::Message| {
        m.role == Role::User && m.content.iter().any(|b| matches!(b, B::Text { .. }))
    };
    let mut head: Vec<String> = Vec::new();
    let mut rest = messages;
    if let Some(first) = messages.first() {
        if first.content.iter().any(|b| matches!(b, B::Text { text } if text.starts_with("<summary of earlier conversation>"))) {
            let joined: String = first.content.iter().map(|b| if let B::Text { text } = b { text.as_str() } else { "" }).collect();
            head = vec![trim(&joined).to_string()];
            rest = &messages[1..];
        }
    }
    let mut turns: Vec<String> = Vec::new();
    let mut cur: Vec<String> = Vec::new();
    for m in rest {
        if starts_turn(m) && !cur.is_empty() {
            turns.push(cur.join("\n"));
            cur.clear();
        }
        cur.extend(render(m));
    }
    if !cur.is_empty() {
        turns.push(cur.join("\n"));
    }
    let mut kept: Vec<String> = turns.into_iter().filter(|t| !trim(t).is_empty()).collect();
    if kept.is_empty() && head.is_empty() {
        return String::new();
    }
    let budget = max_tokens as f64 * 3.5;
    let size = |xs: &[String]| xs.iter().map(|x| len16(x) + 2).sum::<usize>() as f64;
    let mut dropped = 0;
    while kept.len() > 1 && size(&head) + size(&kept) > budget {
        kept.remove(0);
        dropped += 1;
    }
    if kept.len() == 1 && size(&head) + size(&kept) > budget {
        let room = (budget - size(&head)).max(0.0);
        let l = len16(&kept[0]) as f64;
        // JS slice(l - room) with a fractional start truncates toward zero
        let start = (l - room).max(0.0).trunc() as usize;
        kept[0] = format!("…{}", slice16(&kept[0], start, usize::MAX));
    }
    let mut out = head;
    if dropped > 0 {
        out.push(format!(
            "[… {dropped} earlier turn{} omitted to stay under ~{}k tokens]",
            if dropped == 1 { "" } else { "s" },
            js_round(max_tokens as f64 / 1000.0)
        ));
    }
    out.extend(kept);
    out.join("\n\n")
}

fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}
