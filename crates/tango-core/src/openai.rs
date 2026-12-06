//! OpenAI chat-completions adapter: message flattening, usage mapping, SSE stream folding.
//! Mirrors src/core/models/openai.ts (the pure parts; HTTP/retry land with the serve port).
use serde_json::{json, Map, Value};

pub fn parse_usage(u: &Value) -> Value {
    let input = u["prompt_tokens"].as_u64().unwrap_or(0);
    let d = &u["prompt_tokens_details"];
    let output = (u["completion_tokens"].as_u64().unwrap_or(0)).max(
        u["total_tokens"]
            .as_u64()
            .unwrap_or(0)
            .saturating_sub(input),
    );
    let mut out = Map::new();
    out.insert("input".into(), json!(input));
    out.insert("output".into(), json!(output));
    let read = d["cached_tokens"]
        .as_u64()
        .or_else(|| u["prompt_cache_hit_tokens"].as_u64());
    if let Some(r) = read {
        out.insert("cacheRead".into(), json!(r));
    }
    let write = d["cache_write_tokens"]
        .as_u64()
        .or_else(|| d["cache_creation_input_tokens"].as_u64());
    if let Some(w) = write {
        out.insert("cacheWrite".into(), json!(w));
    }
    Value::Object(out)
}

pub fn parse_args(raw: &str) -> Value {
    if raw.trim().is_empty() {
        return json!({});
    }
    serde_json::from_str(raw).unwrap_or_else(|_| json!(raw))
}

pub fn args_object(input: &Value) -> Value {
    if input.is_object() {
        input.clone()
    } else {
        json!({})
    }
}

pub fn to_openai_messages(system: &str, messages: &[Value], system_role: &str) -> Vec<Value> {
    let mut out = vec![json!({"role": system_role, "content": system})];
    for m in messages {
        let content = m["content"].as_array().cloned().unwrap_or_default();
        if m["role"] == "user" {
            for r in content.iter().filter(|b| b["type"] == "tool_result") {
                let text: Vec<String> = r["content"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|c| {
                                if c["type"] == "text" {
                                    c["text"].as_str().unwrap_or("").to_string()
                                } else {
                                    "[image]".to_string()
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                out.push(
                    json!({"role":"tool","tool_call_id":r["toolCallId"],"content":text.join("\n")}),
                );
            }
            let rest: Vec<&Value> = content
                .iter()
                .filter(|b| b["type"] != "tool_result")
                .collect();
            if !rest.is_empty() {
                let parts: Vec<Value> = rest
                    .iter()
                    .map(|b| match b["type"].as_str().unwrap_or("") {
                        "text" => json!({"type":"text","text":b["text"]}),
                        "image" => json!({"type":"image_url","image_url":{"url":format!("data:{};base64,{}", b["mimeType"].as_str().unwrap_or(""), b["data"].as_str().unwrap_or(""))}}),
                        _ => json!({"type":"text","text":""}),
                    })
                    .collect();
                out.push(json!({"role":"user","content":parts}));
            }
        } else {
            let text: String = content
                .iter()
                .filter(|b| b["type"] == "text")
                .map(|b| b["text"].as_str().unwrap_or(""))
                .collect();
            let thinking: String = content
                .iter()
                .filter(|b| b["type"] == "thinking")
                .map(|b| b["text"].as_str().unwrap_or(""))
                .collect();
            let calls: Vec<&Value> = content
                .iter()
                .filter(|b| b["type"] == "tool_call")
                .collect();
            // nothing to say and nothing to call (an interrupted or refused turn): strict
            // endpoints reject an empty assistant message, so it is not sent at all
            if text.trim().is_empty() && calls.is_empty() {
                continue;
            }
            let mut msg = Map::new();
            msg.insert("role".into(), json!("assistant"));
            if !text.trim().is_empty() || calls.is_empty() {
                msg.insert("content".into(), json!(text));
            }
            if !thinking.is_empty() {
                msg.insert("reasoning_content".into(), json!(thinking));
            }
            if !calls.is_empty() {
                let tcs: Vec<Value> = calls
                    .iter()
                    .map(|c| {
                        let mut f = json!({"id":c["id"],"type":"function","function":{"name":c["name"],"arguments":serde_json::to_string(&args_object(&c["input"])).unwrap()}});
                        if !c["extra"].is_null() {
                            f["extra_content"] = c["extra"].clone();
                        }
                        f
                    })
                    .collect();
                msg.insert("tool_calls".into(), json!(tcs));
            }
            out.push(Value::Object(msg));
        }
    }
    out
}

pub fn sse_data(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = String::new();
    for ch in body.chars() {
        if ch == '\n' {
            let line = buf.trim_end_matches('\r').to_string();
            buf.clear();
            if let Some(rest) = line.strip_prefix("data:") {
                out.push(rest.trim().to_string());
            }
        } else {
            buf.push(ch);
        }
    }
    let rest = buf.trim();
    if let Some(r) = rest.strip_prefix("data:") {
        out.push(r.trim().to_string());
    }
    out
}

/// Incremental chat-completions SSE fold: feed each `data:` payload, then finish().
pub struct Folder {
    spec_id: String,
    model_id: Value,
    rfield: String,
    text: String,
    thinking: String,
    calls: Vec<(i64, String, String, String, Option<Value>)>,
    usage: Value,
    finish: Option<String>,
    pub ended: bool,
    /// set when feed() failed on an `error` event: (retry class, reason, blocked detail)
    pub api_error: Option<(&'static str, String, Option<String>)>,
}

impl Folder {
    pub fn new(spec: &Value) -> Self {
        Folder {
            spec_id: spec["id"].as_str().unwrap_or("?").to_string(),
            model_id: spec["id"].clone(),
            rfield: spec["reasoningField"]
                .as_str()
                .unwrap_or("reasoning_content")
                .to_string(),
            text: String::new(),
            thinking: String::new(),
            calls: Vec::new(),
            usage: json!({"input":0,"output":0}),
            finish: None,
            ended: false,
            api_error: None,
        }
    }

    /// One SSE payload → the stream events it yields. `[DONE]` sets `ended`.
    pub fn feed(&mut self, data: &str) -> Result<Vec<Value>, String> {
        let mut events = Vec::new();
        if self.ended {
            return Ok(events);
        }
        if data == "[DONE]" {
            self.ended = true;
            return Ok(events);
        }
        let ev: Value = serde_json::from_str(data).map_err(|_| {
            format!(
                "{}: malformed stream event: {}",
                self.spec_id,
                &data.chars().take(200).collect::<String>()
            )
        })?;
        if !ev["error"].is_null() {
            let (msg, retry, reason, blocked) =
                crate::modelutil::stream_api_error(&self.spec_id, &ev["error"]);
            self.api_error = Some((retry, reason, blocked));
            return Err(msg);
        }
        if !ev["usage"].is_null() {
            let u = parse_usage(&ev["usage"]);
            for (k, v) in u.as_object().unwrap() {
                self.usage[k] = v.clone();
            }
        }
        let Some(choice) = ev["choices"].as_array().and_then(|a| a.first()) else {
            return Ok(events);
        };
        let d = &choice["delta"];
        if let Some(rd) = d[self.rfield.as_str()].as_str() {
            if !rd.is_empty() {
                self.thinking += rd;
                events.push(json!({"type":"thinking","delta":rd}));
            }
        }
        if let Some(c) = d["content"].as_str() {
            if !c.is_empty() {
                self.text += c;
                events.push(json!({"type":"text","delta":c}));
            }
        }
        if let Some(tcs) = d["tool_calls"].as_array() {
            for tc in tcs {
                let idx = tc["index"].as_i64().unwrap_or(0);
                let pos = match self.calls.iter().position(|c| c.0 == idx) {
                    Some(p) => p,
                    None => {
                        let id = tc["id"]
                            .as_str()
                            .map(String::from)
                            .unwrap_or_else(|| format!("call_{idx}"));
                        let name = tc["function"]["name"].as_str().unwrap_or("").to_string();
                        events.push(json!({"type":"tool_call_start","id":id,"name":name}));
                        self.calls.push((idx, id, name, String::new(), None));
                        self.calls.len() - 1
                    }
                };
                if let Some(id) = tc["id"].as_str() {
                    self.calls[pos].1 = id.to_string();
                }
                if let Some(n) = tc["function"]["name"].as_str() {
                    if !n.is_empty() {
                        self.calls[pos].2 = n.to_string();
                    }
                }
                if !tc["extra_content"].is_null() {
                    self.calls[pos].4 = Some(tc["extra_content"].clone());
                }
                if let Some(a) = tc["function"]["arguments"].as_str() {
                    if !a.is_empty() {
                        self.calls[pos].3 += a;
                        events.push(
                            json!({"type":"tool_call_delta","id":self.calls[pos].1,"delta":a}),
                        );
                    }
                }
            }
        }
        if let Some(f) = choice["finish_reason"].as_str() {
            self.finish = Some(f.to_string());
        }
        Ok(events)
    }

    /// The final assistant message.
    pub fn finish(&self) -> Value {
        let mut content: Vec<Value> = Vec::new();
        if !self.thinking.is_empty() {
            content.push(json!({"type":"thinking","text":self.thinking}));
        }
        if !self.text.is_empty() {
            content.push(json!({"type":"text","text":self.text}));
        }
        for (_, id, name, args, extra) in &self.calls {
            let mut c = json!({"type":"tool_call","id":id,"name":name,"input":parse_args(args)});
            if let Some(e) = extra {
                c["extra"] = e.clone();
            }
            content.push(c);
        }
        let blocked = matches!(
            self.finish.as_deref(),
            Some("sensitive") | Some("content_filter") | Some("data_inspection_failed")
        );
        let stop = if !self.calls.is_empty() {
            "tool_use"
        } else if self.finish.as_deref() == Some("length") {
            "length"
        } else if blocked {
            "content_filter"
        } else {
            "stop"
        };
        json!({"role":"assistant","content":content,"usage":self.usage,"model":self.model_id,"stopReason":stop})
    }
}

/// Fold an SSE body into stream events + the final assistant message (streamOnce's loop).
pub fn stream_events(spec: &Value, body: &str) -> Result<(Vec<Value>, Value), String> {
    let mut f = Folder::new(spec);
    let mut events = Vec::new();
    for data in sse_data(body) {
        events.extend(f.feed(&data)?);
        if f.ended {
            break;
        }
    }
    let message = f.finish();
    events.push(json!({"type":"done","message":message.clone()}));
    Ok((events, message))
}

/// The chat-completions request body streamOnce posts (openai.ts).
pub fn request_body(spec: &Value, req: &Value) -> Value {
    let base = spec["baseUrl"].as_str().unwrap_or("");
    let native = regex::Regex::new(r"api\.openai\.com")
        .unwrap()
        .is_match(base);
    let system_role = if native { "developer" } else { "system" };
    let max_key = if native {
        "max_completion_tokens"
    } else {
        "max_tokens"
    };
    let max_tokens = req
        .get("maxTokens")
        .and_then(Value::as_u64)
        .or_else(|| spec.get("maxTokens").and_then(Value::as_u64))
        .unwrap_or(8192);
    let mut body = json!({
        "model": spec["model"],
        "messages": to_openai_messages(req["system"].as_str().unwrap_or(""), req["messages"].as_array().unwrap_or(&vec![]), system_role),
        "stream": true,
        "stream_options": {"include_usage": true}
    });
    body[max_key] = json!(max_tokens);
    if let Some(effort) = req.get("effort").and_then(Value::as_str) {
        if !effort.is_empty() && spec["reasoning"].as_bool() != Some(false) {
            let extra =
                crate::reasoning::openai_effort(spec["model"].as_str().unwrap_or(""), base, effort);
            if let (Some(a), Some(b)) = (body.as_object_mut(), extra.as_object()) {
                for (k, v) in b {
                    a.insert(k.clone(), v.clone());
                }
            }
        }
    }
    if let Some(tb) = spec.get("thinkingBudget").and_then(Value::as_u64) {
        body["thinking_budget"] = json!(tb);
    }
    let tools = req["tools"].as_array().cloned().unwrap_or_default();
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools.iter().map(|t| json!({"type":"function","function":{"name":t["name"],"description":t["description"],"parameters":t["input"]}})).collect());
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_openai_rules() {
        let spec = json!({"id":"m","model":"gpt-5","baseUrl":"https://api.openai.com/v1"});
        let req = json!({"system":"s","messages":[],"tools":[]});
        let b = request_body(&spec, &req);
        assert_eq!(b["messages"][0]["role"], json!("developer"));
        assert!(b.get("max_completion_tokens").is_some());
        assert!(b.get("max_tokens").is_none());
        let spec2 = json!({"id":"m","model":"gpt-x","baseUrl":"https://gw.example/v1"});
        let b2 = request_body(&spec2, &req);
        assert_eq!(b2["messages"][0]["role"], json!("system"));
        assert!(b2.get("max_tokens").is_some());
    }
    #[test]
    fn usage_and_args() {
        assert_eq!(
            parse_usage(&json!({"prompt_tokens":10,"completion_tokens":2,"total_tokens":12})),
            json!({"input":10,"output":2})
        );
        assert_eq!(
            parse_usage(&json!({"prompt_tokens":10,"completion_tokens":0,"total_tokens":15})),
            json!({"input":10,"output":5})
        );
        assert_eq!(
            parse_usage(&json!({"prompt_tokens":10,"prompt_tokens_details":{"cached_tokens":4}})),
            json!({"input":10,"output":0,"cacheRead":4})
        );
        assert_eq!(parse_args(""), json!({}));
        assert_eq!(parse_args("not json"), json!("not json"));
        assert_eq!(parse_args("{\"a\":1}"), json!({"a":1}));
        assert_eq!(args_object(&json!("s")), json!({}));
    }
    #[test]
    fn stream_folds_text_thinking_calls() {
        let body = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"bash\",\"arguments\":\"{\\\"command\\\":\"}}]}}]}\n\ndata: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"echo hi\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: {\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n";
        let (events, msg) = stream_events(&json!({"id":"m/x"}), body).unwrap();
        assert_eq!(events[0]["type"], "thinking");
        assert_eq!(events[1]["type"], "text");
        assert_eq!(events[2]["type"], "tool_call_start");
        assert_eq!(msg["stopReason"], "tool_use");
        assert_eq!(msg["content"][2]["input"], json!({"command":"echo hi"}));
        assert_eq!(msg["usage"], json!({"input":5,"output":2}));
    }
    #[test]
    fn messages_flatten_tool_results_and_images() {
        let msgs = vec![
            json!({"role":"user","content":[{"type":"tool_result","toolCallId":"c1","content":[{"type":"text","text":"ok"}]},{"type":"text","text":"q"},{"type":"image","mimeType":"image/png","data":"AA"}]}),
            json!({"role":"assistant","content":[{"type":"thinking","text":"t"},{"type":"tool_call","id":"c1","name":"bash","input":{"command":"x"}}]}),
        ];
        let out = to_openai_messages("sys", &msgs, "system");
        assert_eq!(out[0]["role"], "system");
        assert_eq!(out[1]["role"], "tool");
        assert_eq!(
            out[2]["content"][1]["image_url"]["url"],
            "data:image/png;base64,AA"
        );
        assert_eq!(out[3]["reasoning_content"], "t");
        assert!(
            out[3].get("content").is_none(),
            "content omitted when only calls"
        );
        assert_eq!(
            out[3]["tool_calls"][0]["function"]["arguments"],
            "{\"command\":\"x\"}"
        );
    }
    #[test]
    fn empty_assistant_turns_are_not_sent() {
        // an interrupted or refused turn leaves an assistant message with no text and no call;
        // strict endpoints (Kimi) reject it: "message with role 'assistant' must not be empty"
        let msgs = vec![
            json!({"role":"user","content":[{"type":"text","text":"a"}]}),
            json!({"role":"assistant","content":[]}),
            json!({"role":"assistant","content":[{"type":"thinking","text":"t"}]}),
            json!({"role":"user","content":[{"type":"text","text":"b"}]}),
            json!({"role":"assistant","content":[{"type":"text","text":"answer"}]}),
        ];
        let out = to_openai_messages("sys", &msgs, "system");
        let roles: Vec<&str> = out
            .iter()
            .map(|m| m["role"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(
            roles,
            vec!["system", "user", "user", "assistant"],
            "no empty assistant message"
        );
    }
}
