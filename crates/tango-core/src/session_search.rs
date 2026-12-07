//! Search past sessions (~/.tango/sessions). Mirrors src/core/tools/session-search.ts.
use crate::paths::sessions_dir;
use crate::tools::{error, text, truncate, MAX_OUTPUT};
use serde_json::Value;

fn entry_text(e: &Value) -> Option<(String, String, String)> {
    match e["kind"].as_str()? {
        "message" => {
            let t: String = e["message"]["content"]
                .as_array()?
                .iter()
                .filter(|b| b["type"] == "text")
                .map(|b| b["text"].as_str().unwrap_or(""))
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string();
            if t.is_empty() {
                None
            } else {
                Some((
                    e["message"]["role"].as_str().unwrap_or("").to_string(),
                    e["ts"].as_str().unwrap_or("").to_string(),
                    t,
                ))
            }
        }
        "compaction" => Some((
            "summary".into(),
            e["ts"].as_str().unwrap_or("").to_string(),
            e["summary"].as_str().unwrap_or("").to_string(),
        )),
        "handoff" => Some((
            "handoff".into(),
            e["ts"].as_str().unwrap_or("").to_string(),
            e["summary"].as_str().unwrap_or("").to_string(),
        )),
        _ => None,
    }
}

fn snippet(s: &str, at: usize, len: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    let from = at.saturating_sub(120);
    let to = (at + len + 240).min(chars.len());
    let mid: String = chars[from..to].iter().collect();
    let mid = regex::Regex::new(r"\s+").unwrap().replace_all(&mid, " ");
    format!(
        "{}{mid}{}",
        if from > 0 { "…" } else { "" },
        if to < chars.len() { "…" } else { "" }
    )
}

fn compile(query: &str) -> regex::Regex {
    regex::RegexBuilder::new(query)
        .case_insensitive(true)
        .build()
        .unwrap_or_else(|_| {
            let escaped = regex::Regex::new(r"[.*+?^${}()|\[\]\\]")
                .unwrap()
                .replace_all(query, |c: &regex::Captures| format!("\\{}", &c[0]));
            regex::RegexBuilder::new(&escaped)
                .case_insensitive(true)
                .build()
                .unwrap()
        })
}

pub fn session_search(query: &str, limit: usize, cwd: Option<&str>, current: &str) -> Value {
    if query.trim().is_empty() {
        return error("empty query".into());
    }
    let dir = sessions_dir();
    if !dir.exists() {
        return text("no sessions yet".into());
    }
    let re = compile(query);
    struct Hit {
        id: String,
        created_at: String,
        cwd: String,
        topic: String,
        snippets: Vec<String>,
        total: usize,
    }
    let mut hits: Vec<Hit> = Vec::new();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return text("no sessions yet".into());
    };
    for f in rd.flatten() {
        let name = f.file_name().to_string_lossy().to_string();
        if !name.ends_with(".jsonl") {
            continue;
        }
        let id = name.trim_end_matches(".jsonl").to_string();
        if id == current {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(f.path()) else {
            continue;
        };
        let mut hit = Hit {
            id: id.clone(),
            created_at: String::new(),
            cwd: String::new(),
            topic: String::new(),
            snippets: Vec::new(),
            total: 0,
        };
        for line in raw.split('\n') {
            if line.trim().is_empty() {
                continue;
            }
            let Ok(e) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if e["kind"] == "meta" {
                hit.created_at = e["createdAt"].as_str().unwrap_or("").to_string();
                hit.cwd = e["cwd"].as_str().unwrap_or("").to_string();
                continue;
            }
            let Some((who, ts, t)) = entry_text(&e) else {
                continue;
            };
            if hit.topic.is_empty() && who == "user" {
                hit.topic = regex::Regex::new(r"\s+")
                    .unwrap()
                    .replace_all(&t.chars().take(80).collect::<String>(), " ")
                    .to_string();
            }
            let Some(m) = re.find(&t) else { continue };
            hit.total += 1;
            if hit.snippets.len() < 3 {
                let at = t.chars().take(m.start()).count();
                let len = m.as_str().chars().count();
                hit.snippets.push(format!(
                    "  [{} {who}] {}",
                    &ts[..ts.len().min(16)],
                    snippet(&t, at, len)
                ));
            }
        }
        if hit.total > 0 && cwd.map(|c| c == hit.cwd).unwrap_or(true) {
            hits.push(hit);
        }
    }
    if hits.is_empty() {
        return text(format!(
            "no past session mentions /{query}/ (searched {})",
            dir.display()
        ));
    }
    hits.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    let out: Vec<String> = hits
        .iter()
        .take(limit)
        .map(|h| {
            format!(
                "{}  {}  cwd={}  {} matching entries\n  topic: {}\n{}",
                h.id,
                &h.created_at[..h.created_at.len().min(16)],
                h.cwd,
                h.total,
                h.topic,
                h.snippets.join("\n")
            )
        })
        .collect();
    let more = if hits.len() > limit {
        format!("\n…{} more sessions match", hits.len() - limit)
    } else {
        String::new()
    };
    text(truncate(&(out.join("\n\n") + &more), MAX_OUTPUT))
}
