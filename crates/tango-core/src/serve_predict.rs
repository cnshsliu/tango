//! Predict what the user will type next after a turn. Only judge metadata, not the suggestions,
//! goes in the session log. One option → ghost text in the input (Tab accepts); several → the
//! TUI's quick-reply picker. `predictNext: false` in config turns it off.
use super::*;

const SYSTEM: &str = "You predict what the human will type next in a coding-agent chat. Answer with JSON only: {\"options\":[\"...\", ...]} — 1 to 4 items, most likely first. Each item is the human's next message, written in their voice and their language, short (under 60 characters), no quotes inside. Give exactly 1 item when one reply clearly dominates; otherwise 2–4 distinct ones (e.g. approve, ask for a change, ask a question). Only options that make sense as the human's reply to the last assistant message.";

pub struct Prediction {
    pub options: Vec<String>,
}

impl Serve {
    pub(super) fn predict(&self, agent: &mut A) {
        if self.config.lock().unwrap()["predictNext"] == json!(false) {
            return;
        }
        let mut messages: Vec<Value> = Vec::new();
        let all = self.st().messages();
        for m in all.iter().rev().take(6).rev() {
            let text: String = m["content"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter(|b| b["type"] == "text")
                        .map(|b| b["text"].as_str().unwrap_or(""))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            let text = crate::jsstr::take16(crate::jsstr::trim(&text), 800);
            if !text.is_empty() {
                messages
                    .push(json!({"role": m["role"], "content": [{"type": "text", "text": text}]}));
            }
        }
        if messages.is_empty() {
            return;
        }
        messages.push(json!({"role": "user", "content": [{"type": "text", "text": "Predict my next message now. JSON only."}]}));
        let mut req = json!({"system": SYSTEM, "messages": messages, "tools": []});
        // a few short lines: never the model's full output budget
        req["maxTokens"] = json!(agent
            .model()
            .get("maxTokens")
            .and_then(Value::as_f64)
            .filter(|n| *n >= 1.0)
            .unwrap_or(f64::INFINITY)
            .min(300.0) as u64);
        // This one rides the cheap end: it guesses what the *human* will type, over the last few
        // messages only, and a wrong guess costs an ignored chip — so a strong session model has
        // nothing to gain from answering it.
        let Ok(msg) = agent.stream_model_quiet_cheap("predict", &req) else {
            return;
        };
        if msg["stopReason"] != "stop" {
            return;
        }
        let raw: String = msg["content"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|b| b["type"] == "text")
                    .map(|b| b["text"].as_str().unwrap_or(""))
                    .collect()
            })
            .unwrap_or_default();
        let options = parse_options(&raw);
        if options.is_empty() {
            return;
        }
        self.out
            .send(json!({"type": "predict", "options": options}));
    }
}

/// `{"options":[...]}` anywhere in the text; else one option per non-empty line.
pub fn parse_options(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(a) = raw.find('{').and_then(|i| {
        raw[i..]
            .find(']')
            .and_then(|j| raw[i + j..].find('}').map(|k| &raw[i..i + j + k + 1]))
    }) {
        if let Ok(v) = serde_json::from_str::<Value>(a) {
            if let Some(list) = v["options"].as_array() {
                for o in list {
                    if let Some(s) = o.as_str().map(crate::jsstr::trim).filter(|s| !s.is_empty()) {
                        out.push(crate::jsstr::take16(s, 200).to_string());
                    }
                }
            }
        }
    }
    if out.is_empty() {
        for l in raw.lines().map(crate::jsstr::trim).filter(|l| {
            !l.is_empty() && !l.starts_with('{') && !l.starts_with('}') && !l.starts_with('"')
        }) {
            let bare = l
                .trim_start_matches("- ")
                .trim_matches(|c| c == '"' || c == '\'')
                .trim();
            out.push(crate::jsstr::take16(bare, 200).to_string());
        }
    }
    out.truncate(4);
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn options_from_json_or_lines() {
        assert_eq!(
            parse_options("```json\n{\"options\":[\"go on\",\"stop\"]}\n```"),
            ["go on", "stop"]
        );
        assert_eq!(
            parse_options("looks good, continue\nwait, why?"),
            ["looks good, continue", "wait, why?"]
        );
        assert!(parse_options("").is_empty());
    }
}
