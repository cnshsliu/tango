//! Anthropic adapter ported from src/core/models/anthropic.ts: message mapping, input-usage
//! merge, request body and the SSE fold into tango stream events. Transport/retry is M5 wiring.
use crate::modelutil::{parse_event, stream_api_error};
use crate::openai::{args_object, parse_args};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Anthropic's own rule, which the stricter upstreams enforce: an assistant turn's `tool_use`
/// blocks each need a `tool_result` in the user message right after it, and a `tool_result`
/// must answer a `tool_use` in the message right before it. Roles alternate.
///
/// A turn stopped mid-call (an interrupt, a steer, a quit) leaves a `tool_use` with no answer;
/// a rewind or a compaction can cut the other way and leave a `tool_result` whose call is gone.
/// Either one fails every later request — `messages.N: tool_use ids were found without
/// tool_result blocks`, `unexpected tool_use_id found in tool_result blocks` — and, on an
/// upstream that verifies thinking blocks, the mismatched history shows up as an invalid
/// signature instead. History already saved that way is repaired here, at the one place a
/// request is built.
/// A user message has to open with its `tool_result` blocks.
fn has_results(m: &Value) -> bool {
    m["content"]
        .as_array()
        .map(|c| c.iter().any(|b| b["type"] == "tool_result"))
        .unwrap_or(false)
}

fn ensure_pairs(messages: &mut Vec<Value>) {
    for _ in 0..4 {
        let before = messages.clone();
        pass(messages);
        if *messages == before {
            return; // stable: nothing left to repair
        }
    }
}

fn pass(messages: &mut Vec<Value>) {
    // consecutive same-role messages (a tool_result turn and a typed line, two tool rounds
    // split by a rewind) are one message to the API, which needs roles to alternate
    let mut merged: Vec<Value> = Vec::new();
    for m in messages.drain(..) {
        let role = m["role"].as_str().unwrap_or("user").to_string();
        let blocks = m["content"].as_array().cloned().unwrap_or_default();
        match merged.last_mut() {
            Some(last) if last["role"] == json!(role) => {
                let into = last["content"].as_array_mut().unwrap();
                if has_results(&json!({"content": blocks})) {
                    // results open the message they join
                    let mut v = blocks;
                    v.append(into);
                    *into = v;
                } else {
                    into.extend(blocks);
                }
            }
            _ => merged.push(json!({"role": role, "content": blocks})),
        }
    }
    // a tool_use with no answer gets one, so the model is told that call never ran; a
    // tool_result whose tool_use a rewind removed has nothing to answer and goes
    let mut i = 0;
    while i < merged.len() {
        let role = merged[i]["role"].as_str().unwrap_or("").to_string();
        if role == "user" {
            let prior: Vec<String> = if i == 0 {
                Vec::new()
            } else {
                merged[i - 1]["content"]
                    .as_array()
                    .map(|c| {
                        c.iter()
                            .filter(|b| b["type"] == "tool_use")
                            .filter_map(|b| b["id"].as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let kept: Vec<Value> = merged[i]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|b| {
                    b["type"] != "tool_result"
                        || b["tool_use_id"].as_str().is_some_and(|id| prior.iter().any(|p| p == id))
                })
                .collect();
            merged[i]["content"] = json!(kept);
            i += 1;
            continue;
        }
        if role != "assistant" {
            i += 1;
            continue;
        }
        let ids: Vec<String> = merged[i]["content"]
            .as_array()
            .map(|c| {
                c.iter()
                    .filter(|b| b["type"] == "tool_use")
                    .filter_map(|b| b["id"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        if ids.is_empty() {
            i += 1;
            continue;
        }
        let answered: Vec<String> = merged
            .get(i + 1)
            .and_then(|n| n["content"].as_array())
            .map(|c| {
                c.iter()
                    .filter(|b| b["type"] == "tool_result")
                    .filter_map(|b| b["tool_use_id"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let stubs: Vec<Value> = ids
            .iter()
            .filter(|id| !answered.contains(id))
            .map(|id| {
                json!({"type": "tool_result", "tool_use_id": id, "is_error": true,
                       "content": [{"type": "text", "text": "The turn was interrupted before this tool ran."}]})
            })
            .collect();
        if stubs.is_empty() {
            i += 1;
            continue;
        }
        match merged.get(i + 1) {
            Some(next) if next["role"] == "user" => {
                let old = next["content"].as_array().cloned().unwrap_or_default();
                let (mut first, rest): (Vec<Value>, Vec<Value>) =
                    old.into_iter().partition(|b| b["type"] == "tool_result");
                first.extend(stubs); // the answers that came, then the ones that never did
                first.extend(rest);
                merged[i + 1]["content"] = json!(first);
            }
            _ => merged.insert(i + 1, json!({"role": "user", "content": stubs})),
        }
        i += 1;
    }
    // a message left with no blocks at all (every block was dropped) is not a message
    *messages = merged
        .into_iter()
        .filter(|m| m["content"].as_array().map(|c| !c.is_empty()).unwrap_or(false))
        .collect();
}

/// Drop unsigned thinking on replay; map tango blocks to Anthropic content blocks.
pub fn to_anthropic_messages(messages: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = messages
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
        .collect();
    ensure_pairs(&mut out);
    out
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
        "messages": to_anthropic_messages(req["messages"].as_array().unwrap_or(&vec![])),
        "stream": true
    });
    // a request with no system prompt (the /solo side question: the user's text alone) sends no
    // system block at all instead of an empty one the API would reject
    if let Some(s) = req["system"].as_str() {
        body["system"] = json!([{"type": "text", "text": s, "cache_control": {"type": "ephemeral"}}]);
    }
    if req["flowJudge"] == true {
        body["thinking"] = json!({"type":"disabled"});
    } else if let Some(effort) = req.get("effort").and_then(Value::as_str) {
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
    /// Inline `&lt;think&gt;…&lt;/think&gt;` tags inside text blocks (see [`crate::thinktag`]).
    inline: std::cell::RefCell<crate::thinktag::ThinkSplitter>,
    /// Thinking text split out of inline tags; emitted as a leading thinking block on finish.
    inline_thinking: std::cell::RefCell<String>,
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
            inline: std::cell::RefCell::new(crate::thinktag::ThinkSplitter::new()),
            inline_thinking: std::cell::RefCell::new(String::new()),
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
                            let (more_thinking, more_text) = self.inline.borrow_mut().push(t);
                            if !more_thinking.is_empty() {
                                self.inline_thinking.borrow_mut().push_str(&more_thinking);
                                events.push(json!({"type": "thinking", "delta": more_thinking}));
                            }
                            if !more_text.is_empty() {
                                if let Some(b) = blocks.get_mut(&idx) {
                                    let cur = b["text"].as_str().unwrap_or("").to_string();
                                    b["text"] = json!(format!("{cur}{more_text}"));
                                }
                                events.push(json!({"type": "text", "delta": more_text}));
                            }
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
        let (tail_thinking, tail_text) = self.inline.borrow_mut().finish();
        if !tail_thinking.is_empty() {
            self.inline_thinking.borrow_mut().push_str(&tail_thinking);
        }
        let mut content: Vec<Value> = Vec::new();
        let inline = self.inline_thinking.borrow().clone();
        if !inline.is_empty() {
            content.push(json!({"type": "thinking", "text": inline}));
        }
        content.extend(self.blocks.values().cloned());
        if !tail_text.is_empty() {
            content.push(json!({"type": "text", "text": tail_text}));
        }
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
    fn flow_judge_suppresses_thinking_only_for_classification() {
        let spec = json!({"model":"claude-sonnet-4-5"});
        let mut req = json!({"flowJudge":true,"messages":[],"maxTokens":256});
        let b = request_body(&spec, &req);
        assert_eq!(b["thinking"]["type"], "disabled");
        assert_eq!(b["max_tokens"], 256);
        assert!(b.get("flowJudge").is_none());
        req.as_object_mut().unwrap().remove("flowJudge");
        assert!(request_body(&spec, &req).get("thinking").is_none());
    }

    /// A request with no `system` (the /solo side question: the text alone) sends no system
    /// block — not one with a null text the API would reject.
    #[test]
    fn a_request_without_a_system_prompt_has_no_system_block() {
        let spec = json!({"model":"claude-sonnet-4-5"});
        let req = json!({"messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}],"tools":[]});
        let b = request_body(&spec, &req);
        assert!(b.get("system").is_none(), "{b}");
        assert_eq!(b["messages"][0]["role"], json!("user"));
        let with_system = request_body(&spec, &json!({"system":"s","messages":[],"tools":[]}));
        assert_eq!(with_system["system"][0]["text"], json!("s"));
    }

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
    fn blocks(m: &Value) -> Vec<(String, String)> {
        m["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                (
                    b["type"].as_str().unwrap_or("").to_string(),
                    b["id"].as_str().or(b["tool_use_id"].as_str()).unwrap_or("").to_string(),
                )
            })
            .collect()
    }

    /// A turn stopped mid-call (interrupt, steer, quit) saves a tool_use with no result. Sent as
    /// it is, every later request fails: `messages.N: tool_use ids were found without tool_result
    /// blocks`. The repair answers it with an error result saying the tool never ran.
    #[test]
    fn a_tool_use_stopped_before_its_result_gets_one() {
        let ms = json!([
            {"role":"user","content":[{"type":"text","text":"list files"}]},
            {"role":"assistant","content":[{"type":"tool_call","id":"t1","name":"bash","input":{"command":"ls"}}]},
            {"role":"user","content":[{"type":"text","text":"say ok"}]}
        ]);
        let out = to_anthropic_messages(ms.as_array().unwrap());
        assert_eq!(out.len(), 3, "no message added: the user turn after it takes the result");
        assert_eq!(blocks(&out[2]), [("tool_result".into(), "t1".into()), ("text".into(), "".into())],
            "the result opens the user message, before its text");
        assert_eq!(out[2]["content"][0]["is_error"], json!(true));
        assert!(out[2]["content"][0]["content"][0]["text"].as_str().unwrap().contains("interrupted"));
    }

    /// The same, with the stopped turn last: a user message is added to carry the result.
    #[test]
    fn a_trailing_tool_use_gets_a_user_message_of_its_own() {
        let ms = json!([
            {"role":"user","content":[{"type":"text","text":"go"}]},
            {"role":"assistant","content":[{"type":"tool_call","id":"a","name":"read","input":{}},
                                            {"type":"tool_call","id":"b","name":"read","input":{}}]}
        ]);
        let out = to_anthropic_messages(ms.as_array().unwrap());
        assert_eq!(out.len(), 3);
        assert_eq!(out[2]["role"], "user");
        assert_eq!(blocks(&out[2]), [("tool_result".into(), "a".into()), ("tool_result".into(), "b".into())]);
    }

    /// One round answered and another not: only the unanswered one gets a stub, and the
    /// existing answer stays ahead of it.
    #[test]
    fn only_the_unanswered_tool_use_gets_a_stub() {
        let ms = json!([
            {"role":"assistant","content":[{"type":"tool_call","id":"a","name":"read","input":{}},
                                            {"type":"tool_call","id":"b","name":"read","input":{}}]},
            {"role":"user","content":[{"type":"tool_result","toolCallId":"a","content":[]}]}
        ]);
        let out = to_anthropic_messages(ms.as_array().unwrap());
        let got = blocks(&out[1]);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], ("tool_result".into(), "a".into()), "the real answer first");
        assert_eq!(got[1], ("tool_result".into(), "b".into()));
    }

    /// The API needs alternating roles: a tool_result turn followed by a typed line is one
    /// user message, and a message whose blocks were all dropped disappears.
    #[test]
    fn roles_alternate_and_an_empty_message_disappears() {
        let ms = json!([
            {"role":"user","content":[{"type":"text","text":"one"}]},
            {"role":"user","content":[{"type":"text","text":"two"}]},
            {"role":"assistant","content":[{"type":"thinking","text":"unsigned only"}]},
            {"role":"user","content":[{"type":"text","text":"three"}]}
        ]);
        let out = to_anthropic_messages(ms.as_array().unwrap());
        assert_eq!(out.len(), 1, "the empty assistant went; the user turns it separated merge");
        assert_eq!(out[0]["role"], "user");
        assert_eq!(out[0]["content"].as_array().unwrap().len(), 3, "one, two, three — in order");
    }

    #[test]
    fn a_healthy_history_is_left_alone() {
        let ms = json!([
            {"role":"user","content":[{"type":"text","text":"go"}]},
            {"role":"assistant","content":[{"type":"tool_call","id":"a","name":"read","input":{}}]},
            {"role":"user","content":[{"type":"tool_result","toolCallId":"a","content":[]}]},
            {"role":"assistant","content":[{"type":"text","text":"done"}]}
        ]);
        let out = to_anthropic_messages(ms.as_array().unwrap());
        assert_eq!(out.len(), 4);
        assert_eq!(blocks(&out[2]), [("tool_result".into(), "a".into())], "no stub added");
    }

    #[test]
    fn fold_splits_inline_think_tags_out_of_text_blocks() {
        let body = "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"<think>reasoning</think>hello\"}}\n\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}";
        let ev = stream_events("m", body).unwrap();
        assert_eq!(ev[0]["type"], "thinking");
        assert_eq!(ev[0]["delta"], "reasoning");
        assert_eq!(ev[1]["type"], "text");
        assert_eq!(ev[1]["delta"], "hello");
        let done = ev.last().unwrap();
        assert_eq!(
            done["message"]["content"][0],
            json!({"type":"thinking","text":"reasoning"})
        );
        assert_eq!(
            done["message"]["content"][1],
            json!({"type":"text","text":"hello"})
        );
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
