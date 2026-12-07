//! Anthropic adapter ported from src/core/models/anthropic.ts: message mapping, input-usage
//! merge, request body and the SSE fold into tango stream events. Transport/retry is M5 wiring.
use crate::modelutil::{parse_event, stream_api_error};
use crate::openai::{args_object, parse_args};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Drop unsigned thinking on replay; map tango blocks to Anthropic content blocks.
pub fn to_anthropic_messages(messages: &[Value]) -> Vec<Value> {
    messages
        .iter()
        .map(|m| {
            let content: Vec<Value> = m["content"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter(|b| b["type"].as_str() != Some("thinking") || b["signature"].as_str().map(|s| !s.is_empty()).unwrap_or(false))
                        .filter_map(|b| match b["type"].as_str().unwrap_or("") {
                            "text" => Some(json!({"type": "text", "text": b["text"]})),
                            "image" => Some(json!({"type": "image", "source": {"type": "base64", "media_type": b["mimeType"], "data": b["data"]}})),
                            "tool_call" => Some(json!({"type": "tool_use", "id": b["id"], "name": b["name"], "input": args_object(&b["input"])})),
                            "tool_result" => Some(json!({
                                "type": "tool_result",
                                "tool_use_id": b["toolCallId"],
                                "is_error": b["isError"].as_bool().unwrap_or(false),
                                "content": b["content"].as_array().map(|cs| cs.iter().map(|c| if c["type"].as_str() == Some("text") {
                                    json!({"type": "text", "text": c["text"]})
                                } else {
                                    json!({"type": "image", "source": {"type": "base64", "media_type": c["mimeType"], "data": c["data"]}})
                                }).collect::<Vec<_>>()).unwrap_or_default()
                            })),
                            "thinking" => Some(json!({"type": "thinking", "thinking": b["text"], "signature": b["signature"]})),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            json!({"role": m["role"], "content": content})
        })
        .collect()
}

/// input_tokens excludes cached tokens; a later event wins unless it carries no input counts
/// or only zeros while an earlier event already reported input.
pub fn read_input_usage(usage: &mut Value, u: &Value) {
    if u.is_null() {
        return;
    }
    let fresh = u.get("input_tokens").and_then(Value::as_u64);
    let read = u.get("cache_read_input_tokens").and_then(Value::as_u64);
    let write = u.get("cache_creation_input_tokens").and_then(Value::as_u64);
    if fresh.is_none() && read.is_none() && write.is_none() {
        return;
    }
    let total = fresh.unwrap_or(0) + read.unwrap_or(0) + write.unwrap_or(0);
    if total == 0 && usage["input"].as_u64().unwrap_or(0) > 0 {
        return;
    }
    let obj = usage.as_object_mut().unwrap();
    match read {
        Some(v) => obj.insert("cacheRead".into(), json!(v)),
        None => obj.remove("cacheRead"),
    };
    match write {
        Some(v) => obj.insert("cacheWrite".into(), json!(v)),
        None => obj.remove("cacheWrite"),
    };
    obj.insert("input".into(), json!(total));
}

/// The request body streamOnce posts (before effort/tools are merged by the caller).
pub fn request_body(spec: &Value, req: &Value) -> Value {
    let max_tokens = req
        .get("maxTokens")
        .and_then(Value::as_u64)
        .or_else(|| spec.get("maxTokens").and_then(Value::as_u64))
        .unwrap_or(8192);
    let mut body = json!({
        "model": spec["model"],
        "max_tokens": max_tokens,
        "system": [{"type": "text", "text": req["system"], "cache_control": {"type": "ephemeral"}}],
        "messages": to_anthropic_messages(req["messages"].as_array().unwrap_or(&vec![])),
        "stream": true
    });
    if let Some(effort) = req.get("effort").and_then(Value::as_str) {
        if !effort.is_empty() {
            let extra = crate::reasoning::anthropic_effort(
                spec["model"].as_str().unwrap_or(""),
                effort,
                max_tokens,
            );
            if let (Some(a), Some(b)) = (body.as_object_mut(), extra.as_object()) {
                for (k, v) in b {
                    a.insert(k.clone(), v.clone());
                }
            }
        }
    }
    let tools = req["tools"].as_array().cloned().unwrap_or_default();
    if !tools.is_empty() {
        body["tools"] = Value::Array(
            tools
                .iter()
                .map(|t| json!({"name": t["name"], "description": t["description"], "input_schema": t["input"]}))
                .collect(),
        );
    }
    body
}

/// Incremental Anthropic SSE fold: feed each `data:` payload, then finish().
pub struct Folder {
    spec_id: String,
    blocks: BTreeMap<u64, Value>,
    partial: BTreeMap<u64, String>,
    usage: Value,
    stop_reason: &'static str,
    saw_event: bool,
    /// set when feed() failed on an `error` event: (retry class, reason, blocked detail)
    pub api_error: Option<(&'static str, String, Option<String>)>,
}

impl Folder {
    pub fn new(spec_id: &str) -> Self {
        Folder {
            spec_id: spec_id.to_string(),
            blocks: BTreeMap::new(),
            partial: BTreeMap::new(),
            usage: json!({"input": 0, "output": 0}),
            stop_reason: "stop",
            saw_event: false,
            api_error: None,
        }
    }

    pub fn feed(&mut self, data: &str) -> Result<Vec<Value>, String> {
        let mut events: Vec<Value> = Vec::new();
        let spec_id = self.spec_id.as_str();
        let blocks = &mut self.blocks;
        let partial = &mut self.partial;
        let usage = &mut self.usage;
        self.saw_event = true;
        let ev = parse_event(spec_id, data)?;
        {
            let idx = ev["index"].as_u64().unwrap_or(0);
            match ev["type"].as_str().unwrap_or("") {
                "message_start" => read_input_usage(usage, &ev["message"]["usage"]),
                "content_block_start" => {
                    let cb = &ev["content_block"];
                    match cb["type"].as_str().unwrap_or("") {
                        "text" => {
                            blocks.insert(idx, json!({"type": "text", "text": ""}));
                        }
                        "thinking" => {
                            blocks.insert(idx, json!({"type": "thinking", "text": ""}));
                        }
                        "tool_use" => {
                            blocks.insert(idx, json!({"type": "tool_call", "id": cb["id"], "name": cb["name"], "input": {}}));
                            partial.insert(idx, String::new());
                            events.push(json!({"type": "tool_call_start", "id": cb["id"], "name": cb["name"]}));
                        }
                        _ => {}
                    }
                }
                "content_block_delta" => {
                    let d = &ev["delta"];
                    let btype = blocks
                        .get(&idx)
                        .and_then(|b| b["type"].as_str())
                        .unwrap_or("")
                        .to_string();
                    match (d["type"].as_str().unwrap_or(""), btype.as_str()) {
                        ("text_delta", "text") => {
                            let t = d["text"].as_str().unwrap_or("");
                            if let Some(b) = blocks.get_mut(&idx) {
                                let cur = b["text"].as_str().unwrap_or("").to_string();
                                b["text"] = json!(format!("{cur}{t}"));
                            }
                            events.push(json!({"type": "text", "delta": d["text"]}));
                        }
                        ("thinking_delta", "thinking") => {
                            let t = d["thinking"].as_str().unwrap_or("");
                            if let Some(b) = blocks.get_mut(&idx) {
                                let cur = b["text"].as_str().unwrap_or("").to_string();
                                b["text"] = json!(format!("{cur}{t}"));
                            }
                            events.push(json!({"type": "thinking", "delta": d["thinking"]}));
                        }
                        ("signature_delta", "thinking") => {
                            if let Some(b) = blocks.get_mut(&idx) {
                                b["signature"] = d["signature"].clone();
                            }
                        }
                        ("input_json_delta", "tool_call") => {
                            let add = d["partial_json"].as_str().unwrap_or("");
                            let cur = partial.get(&idx).cloned().unwrap_or_default();
                            partial.insert(idx, format!("{cur}{add}"));
                            let id = blocks
                                .get(&idx)
                                .map(|b| b["id"].clone())
                                .unwrap_or(Value::Null);
                            events.push(json!({"type": "tool_call_delta", "id": id, "delta": d["partial_json"]}));
                        }
                        _ => {}
                    }
                }
                "content_block_stop" => {
                    if blocks.get(&idx).and_then(|b| b["type"].as_str()) == Some("tool_call") {
                        let raw = partial.get(&idx).cloned().unwrap_or_default();
                        if let Some(b) = blocks.get_mut(&idx) {
                            b["input"] = parse_args(&raw);
                        }
                    }
                }
                "message_delta" => {
                    if let Some(o) = ev["usage"]["output_tokens"].as_u64() {
                        usage["output"] = json!(o);
                    }
                    read_input_usage(usage, &ev["usage"]);
                    self.stop_reason = match ev["delta"]["stop_reason"].as_str() {
                        Some("tool_use") => "tool_use",
                        Some("max_tokens") => "length",
                        _ => "stop",
                    };
                }
                "error" => {
                    let (msg, retry, reason, blocked) = stream_api_error(spec_id, &ev["error"]);
                    self.api_error = Some((retry, reason, blocked));
                    return Err(msg);
                }
                _ => {}
            }
        }
        Ok(events)
    }

    pub fn finish(&self) -> Result<Value, String> {
        if !self.saw_event {
            return Err(format!("{}: endpoint returned no SSE events (HTTP 200) — likely a wrong baseUrl or model name for this gateway", self.spec_id));
        }
        let content: Vec<Value> = self.blocks.values().cloned().collect();
        Ok(
            json!({"role": "assistant", "content": content, "usage": self.usage, "model": self.spec_id, "stopReason": self.stop_reason}),
        )
    }
}

/// Fold an Anthropic SSE body into tango stream events (including the final `done`).
pub fn stream_events(spec_id: &str, body: &str) -> Result<Vec<Value>, String> {
    let mut f = Folder::new(spec_id);
    let mut events = Vec::new();
    for data in crate::openai::sse_data(body) {
        events.extend(f.feed(&data)?);
    }
    events.push(json!({"type": "done", "message": f.finish()?}));
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn usage_merge() {
        let mut u = json!({"input": 10, "output": 0});
        read_input_usage(&mut u, &json!({"output_tokens": 3}));
        assert_eq!(u["input"], json!(10));
        read_input_usage(
            &mut u,
            &json!({"input_tokens": 0, "cache_read_input_tokens": 0}),
        );
        assert_eq!(u["input"], json!(10));
        read_input_usage(
            &mut u,
            &json!({"input_tokens": 1, "cache_read_input_tokens": 2}),
        );
        assert_eq!(u["input"], json!(3));
        assert_eq!(u["cacheRead"], json!(2));
    }
    #[test]
    fn unsigned_thinking_dropped() {
        let ms = json!([{"role":"assistant","content":[{"type":"thinking","text":"x"},{"type":"thinking","text":"y","signature":"s"}]}]);
        let out = to_anthropic_messages(ms.as_array().unwrap());
        assert_eq!(out[0]["content"].as_array().unwrap().len(), 1);
    }
    #[test]
    fn fold_tool_args() {
        let body = "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"read\"}}\n\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"a\\\"}\"}}\n\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":1}}";
        let ev = stream_events("m", body).unwrap();
        let done = ev.last().unwrap();
        assert_eq!(done["message"]["content"][0]["input"], json!({"path":"a"}));
        assert_eq!(done["message"]["stopReason"], json!("tool_use"));
    }
}
