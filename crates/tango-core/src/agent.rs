//! The agent loop: user message → model → tools → model until the model stops.
//! Mirrors src/core/agent.ts prompt()/compact() semantics over trait boundaries so the loop
//! can be parity-tested with scripted models/tools; HTTP and real tools arrive with M4/M5.
use crate::cost::cost_usd;
use crate::session::{SessionStore, SUMMARY_OPEN};
use serde_json::{json, Map, Value};

pub const COMPACT_KEEP_TOKENS: u64 = 20_000;
const MAX_STOP_CONTINUES: u32 = 3;

pub fn message_tokens(m: &Value) -> u64 {
    let mut chars = 0usize;
    for b in m["content"].as_array().unwrap_or(&Vec::new()) {
        match b["type"].as_str().unwrap_or("") {
            "text" | "thinking" => chars += b["text"].as_str().unwrap_or("").chars().count(),
            "tool_call" => chars += serde_json::to_string(&b["input"]).unwrap_or_default().len() + b["name"].as_str().unwrap_or("").len(),
            "tool_result" => {
                for c in b["content"].as_array().unwrap_or(&Vec::new()) {
                    chars += if c["type"] == "text" { c["text"].as_str().unwrap_or("").chars().count() } else { 4000 };
                }
            }
            "image" => chars += 4000,
            _ => {}
        }
    }
    (chars as f64 / 3.5).round() as u64
}

fn text_of(m: &Value) -> String {
    m["content"].as_array().map(|a| a.iter().map(|b| if b["type"] == "text" { b["text"].as_str().unwrap_or("") } else { "" }).collect()).unwrap_or_default()
}

fn is_turn_start(m: &Value) -> bool {
    m["role"] == "user" && !m["content"].as_array().map(|a| a.iter().any(|b| b["type"] == "tool_result")).unwrap_or(false)
}

pub fn kept_tail(messages: &[Value], budget: u64) -> usize {
    let mut used = 0u64;
    let mut keep = 0usize;
    for i in (0..messages.len()).rev() {
        used += message_tokens(&messages[i]);
        if used > budget {
            break;
        }
        if is_turn_start(&messages[i]) {
            keep = messages.len() - i;
        }
    }
    keep
}

fn last_turn_start(messages: &[Value]) -> usize {
    for i in (0..messages.len()).rev() {
        if is_turn_start(&messages[i]) {
            return i;
        }
    }
    0
}

pub fn split_point(messages: &[Value]) -> i64 {
    let start = last_turn_start(messages);
    let total: u64 = messages[start..].iter().map(message_tokens).sum();
    let mut used = 0u64;
    for i in start..messages.len() {
        if i > start && messages[i]["role"] == "assistant" && used >= total / 2 {
            return i as i64;
        }
        used += message_tokens(&messages[i]);
    }
    -1
}

pub trait ModelStream {
    /// One request → the stream events (ending with a `done` carrying the message).
    fn stream(&mut self, req: &Value) -> Result<Vec<Value>, String>;
}
pub trait ToolExec {
    fn has(&self, name: &str) -> bool;
    fn schemas(&self) -> Vec<Value>;
    fn execute(&mut self, name: &str, input: &Value, cwd: &str) -> Result<Value, String>;
}
pub trait EventSink {
    /// Returns a veto ({block, reason}) when a listener blocks the event.
    fn emit(&mut self, name: &str, payload: &Value) -> Option<Value>;
}

pub struct Agent<'a, M: ModelStream, T: ToolExec, E: EventSink> {
    pub store: &'a mut SessionStore,
    pub model_stream: M,
    pub tools: T,
    pub events: E,
    pub model: Value,
    pub cwd: String,
    pub effort: Option<String>,
    pub system_suffix: Option<String>,
    pub max_turns: u32,
    pub compact_at: f64,
    pub total_cost_usd: f64,
    pub log: Vec<Value>,
    supplements: Vec<(String, bool)>,
    hook_context: Vec<String>,
    hook_stop: Option<String>,
    pub aborted: bool,
    pub abort_signal: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    busy: bool,
}

impl<'a, M: ModelStream, T: ToolExec, E: EventSink> Agent<'a, M, T, E> {
    pub fn new(store: &'a mut SessionStore, model_stream: M, tools: T, events: E, model: Value, cwd: &str) -> Self {
        Agent {
            store, model_stream, tools, events, model, cwd: cwd.to_string(),
            effort: None, system_suffix: None, max_turns: 64, compact_at: 0.75,
            total_cost_usd: 0.0, log: Vec::new(), supplements: Vec::new(),
            hook_context: Vec::new(), hook_stop: None, aborted: false, abort_signal: None, busy: false,
        }
    }

    pub fn supplement(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.supplements.push((text.trim().to_string(), false));
        }
    }
    pub fn deliver(&mut self, text: &str) -> &'static str {
        if self.busy {
            self.supplements.push((text.to_string(), true));
            "supplement"
        } else {
            let _ = self.store.append_message(json!({"role":"user","content":[{"type":"text","text":text}]}), None);
            "stored"
        }
    }
    pub fn add_context(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.hook_context.push(text.trim().to_string());
        }
    }
    pub fn request_stop(&mut self, reason: &str) {
        if self.busy && self.hook_stop.is_none() {
            self.hook_stop = Some(reason.to_string());
        }
    }
    pub fn abort(&mut self) {
        self.aborted = true;
    }

    fn aborted(&self) -> bool {
        self.aborted || self.abort_signal.as_ref().map(|f| f.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or(false)
    }

    fn emit(&mut self, name: &str, payload: Value) -> Option<Value> {
        self.log.push(json!({"event":name,"payload":payload.clone()}));
        self.events.emit(name, &payload)
    }

    fn flush_supplements(&mut self) {
        while !self.hook_context.is_empty() {
            let t = self.hook_context.remove(0);
            let _ = self.store.append_message(json!({"role":"user","content":[{"type":"text","text":format!("[hook context] {t}")}]}), None);
        }
        while !self.supplements.is_empty() {
            let (t, raw) = self.supplements.remove(0);
            let text = if raw { t } else { format!("（补充）{t}") };
            let _ = self.store.append_message(json!({"role":"user","content":[{"type":"text","text":text}]}), None);
        }
    }

    fn estimate_tokens(&self) -> u64 {
        self.store.messages().iter().map(message_tokens).sum()
    }

    fn request(&self) -> Value {
        json!({
            "system": self.system_suffix.clone().unwrap_or_default(),
            "messages": self.store.messages(),
            "tools": self.tools.schemas(),
            "maxTokens": self.model["maxTokens"],
            "effort": self.effort,
        })
    }

    fn run_tool(&mut self, call: &Value) -> Value {
        let name = call["name"].as_str().unwrap_or("");
        let id = call["id"].as_str().unwrap_or("");
        let fail = |text: String| json!({"type":"tool_result","toolCallId":id,"content":[{"type":"text","text":text}],"isError":true});
        if !self.tools.has(name) {
            return fail(format!("unknown tool: {name}"));
        }
        if !call["input"].is_object() {
            let raw = if call["input"].is_string() { call["input"].as_str().unwrap_or("").chars().take(300).collect::<String>() } else { serde_json::to_string(&call["input"]).unwrap_or_default() };
            return fail(format!("invalid arguments for {name}: expected a JSON object, got {raw}"));
        }
        if let Some(v) = self.emit("before_tool", json!({"call":call})) {
            if v["block"] == json!(true) {
                let result = json!({"content":[{"type":"text","text":format!("blocked: {}", v["reason"].as_str().unwrap_or(""))}],"isError":true});
                self.emit("after_tool", json!({"call":call,"result":result,"ms":0}));
                return json!({"type":"tool_result","toolCallId":id,"content":result["content"],"isError":true});
            }
        }
        let result = match self.tools.execute(name, &call["input"], &self.cwd) {
            Ok(r) => r,
            Err(e) => {
                if self.aborted() {
                    return fail("aborted".into());
                }
                json!({"content":[{"type":"text","text":format!("tool failed: {e}")}],"isError":true})
            }
        };
        self.emit("after_tool", json!({"call":call,"result":result,"ms":0}));
        json!({"type":"tool_result","toolCallId":id,"content":result["content"],"isError":result["isError"]})
    }

    fn hook_stopped(&mut self, reason: &str) -> Value {
        let msg = json!({"role":"assistant","content":[{"type":"text","text":format!("[hook] {reason}")}],"stopReason":"stop"});
        let _ = self.store.append_message(msg.clone(), None);
        self.emit("message", json!({"message":msg.clone()}));
        msg
    }

    fn content_filtered(&mut self, prompt_at: usize, message: &Value) -> Value {
        let _ = self.store.rewind_to(prompt_at.saturating_sub(1));
        let text = format!(
            "⚠️ {} 的内容审查拦截了这条提问，没有作答。原文已移出后续上下文（会话文件仍保留，/find 可找回）；改写后重发，或 /model 换一个模型。",
            self.model["id"].as_str().unwrap_or("")
        );
        let note = json!({"role":"assistant","model":message["model"],"content":[{"type":"text","text":text}],"stopReason":"content_filter"});
        let _ = self.store.append_message(note.clone(), None);
        note
    }

    pub fn compact(&mut self, trigger: &str) -> bool {
        let messages = self.store.messages();
        if messages.len() < 4 {
            return false;
        }
        if let Some(v) = self.emit("before_compact", json!({"trigger":trigger})) {
            if v["block"] == json!(true) {
                return false;
            }
        }
        let has_prev = messages[0]["role"] == "user" && text_of(&messages[0]).starts_with(SUMMARY_OPEN);
        let body: Vec<Value> = if has_prev { messages[1..].to_vec() } else { messages.clone() };
        let window = self.model["contextWindow"].as_u64().unwrap_or(128_000);
        let budget = COMPACT_KEEP_TOKENS.min((window as f64 * 0.25).round() as u64);
        let mut keep = kept_tail(&body, budget);
        let mut older: Vec<Value> = body[..body.len() - keep].to_vec();
        if older.is_empty() {
            let last = last_turn_start(&body);
            if last > 0 {
                older = body[..last].to_vec();
                keep = body.len() - last;
            }
        }
        if keep == 0 || older.is_empty() {
            let half = split_point(&body);
            if half > 0 {
                older = body[..half as usize].to_vec();
                keep = body.len() - half as usize;
            } else {
                older = body.clone();
                keep = 0;
            }
        }
        let prev = if has_prev { self.store.last_summary() } else { None };
        let transcript: String = older
            .iter()
            .map(|m| {
                let role = m["role"].as_str().unwrap_or("");
                let parts: Vec<String> = m["content"].as_array().map(|a| a.iter().map(|b| match b["type"].as_str().unwrap_or("") {
                    "text" => format!("{role}: {}", b["text"].as_str().unwrap_or("")),
                    "tool_call" => format!("assistant called {}: {}", b["name"].as_str().unwrap_or(""), serde_json::to_string(&b["input"]).unwrap_or_default().chars().take(400).collect::<String>()),
                    "tool_result" => format!("tool result: {}", b["content"].as_array().map(|a| a.iter().map(|c| c["text"].as_str().unwrap_or("").chars().take(2000).collect::<String>()).collect::<Vec<_>>().join("")).unwrap_or_default()),
                    _ => String::new(),
                }).collect()).unwrap_or_default();
                parts.join("\n")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let text = match &prev {
            Some(p) => format!("<previous summary>\n{p}\n</previous summary>\n\n{transcript}\n\nSummarize the conversation above. Use exactly these markdown sections: ## Goal, ## Constraints, ## Progress, ## Key Decisions (with reasons), ## Next Steps, ## Critical Context (exact paths, commands, ids, error messages, numbers). Omit a section only when it is empty. Be dense and factual. This is data for a successor model that will NOT see the original messages, not a reply to a human. Write in the language the user used. The most recent messages stay in context verbatim after this summary, so focus on what came before them."),
            None => format!("{transcript}\n\nSummarize the conversation above. Use exactly these markdown sections: ## Goal, ## Constraints, ## Progress, ## Key Decisions (with reasons), ## Next Steps, ## Critical Context (exact paths, commands, ids, error messages, numbers). Omit a section only when it is empty. Be dense and factual. This is data for a successor model that will NOT see the original messages, not a reply to a human. Write in the language the user used. The most recent messages stay in context verbatim after this summary, so focus on what came before them."),
        };
        let req = json!({"system":"You summarize conversations for other models.","messages":[{"role":"user","content":[{"type":"text","text":text}]}],"tools":[],"maxTokens":4000});
        let Ok(events) = self.model_stream.stream(&req) else { return false };
        let summary: String = events.iter().filter(|e| e["type"] == "done").flat_map(|e| e["message"]["content"].as_array().cloned().unwrap_or_default()).filter(|b| b["type"] == "text").map(|b| b["text"].as_str().unwrap_or("").to_string()).collect();
        if summary.trim().is_empty() {
            return false;
        }
        let _ = self.store.compact(summary.trim(), keep);
        self.emit("after_compact", json!({"trigger":trigger,"summary":summary.trim()}));
        true
    }

    fn compact_if_needed(&mut self) {
        if self.compact_at <= 0.0 {
            return;
        }
        let window = self.model["contextWindow"].as_u64().unwrap_or(128_000);
        if self.estimate_tokens() as f64 >= window as f64 * self.compact_at {
            self.compact("auto");
        }
    }

    pub fn prompt(&mut self, text: &str, display: Option<&str>) -> Result<Value, String> {
        if !std::path::Path::new(&self.cwd).exists() {
            return Err(format!("工作目录不存在：{}。请选择用过的目录，或输入 /路径（也可 /cd <目录>）。", self.cwd));
        }
        if let Some(v) = self.emit("before_prompt", json!({"text":text})) {
            if v["block"] == json!(true) {
                return Err(format!("prompt blocked by hook: {}", v["reason"].as_str().unwrap_or("")));
            }
        }
        let user = json!({"role":"user","content":[{"type":"text","text":text}]});
        self.store.append_message(user, display).map_err(|e| e.to_string())?;
        let prompt_at = self.store.entry_count() - 1;
        self.emit("prompt_start", json!({"text":text}));
        self.busy = true;
        self.hook_stop = None;
        self.aborted = false;
        let mut continued = 0u32;
        let result = (|| -> Result<Value, String> {
            for _turn in 0..self.max_turns {
                self.flush_supplements();
                self.compact_if_needed();
                if let Some(reason) = self.hook_stop.clone() {
                    return Ok(self.hook_stopped(&reason));
                }
                let req = self.request();
                self.emit("before_request", json!({"req":req,"model":self.model}));
                let events = self.model_stream.stream(&req)?;
                let message = events.iter().find(|e| e["type"] == "done").map(|e| e["message"].clone()).ok_or_else(|| format!("{}: stream ended without a final message", self.model["id"].as_str().unwrap_or("")))?;
                self.store.append_message(message.clone(), None).map_err(|e| e.to_string())?;
                let message = if message["stopReason"] == "content_filter" { self.content_filtered(prompt_at, &message) } else { message };
                self.emit("message", json!({"message":message.clone()}));
                let usage = if message["usage"].is_null() { json!({"input":0,"output":0}) } else { message["usage"].clone() };
                let cost = cost_usd(&self.model, &usage);
                self.total_cost_usd += cost;
                self.emit("turn_end", json!({"stopReason":message["stopReason"].as_str().unwrap_or("stop"),"usage":usage,"costUsd":cost}));
                let calls: Vec<Value> = message["content"].as_array().map(|a| a.iter().filter(|b| b["type"] == "tool_call").cloned().collect()).unwrap_or_default();
                if calls.is_empty() {
                    let keep_going = self.emit("before_stop", json!({"message":message,"continued":continued > 0}));
                    let blocked = keep_going.as_ref().map(|v| v["block"] == json!(true)).unwrap_or(false);
                    if !blocked || continued >= MAX_STOP_CONTINUES || self.aborted() {
                        return Ok(message);
                    }
                    continued += 1;
                    let reason = keep_going.unwrap()["reason"].as_str().unwrap_or("").to_string();
                    let _ = self.store.append_message(json!({"role":"user","content":[{"type":"text","text":format!("[Stop hook] {reason}")}]}), None);
                    continue;
                }
                let mut results: Vec<Value> = Vec::new();
                for call in &calls {
                    results.push(self.run_tool(call));
                }
                let _ = self.store.append_message(json!({"role":"user","content":results}), None);
                if self.aborted() {
                    return Ok(json!({"role":"assistant","content":[],"stopReason":"aborted"}));
                }
                if let Some(reason) = self.hook_stop.clone() {
                    return Ok(self.hook_stopped(&reason));
                }
            }
            Err(format!("单轮工具循环已达上限 {} 次（防失控保险丝）。进度已保存：发一句\"继续\"可接着做；长任务可在 ~/.tango/config.json 把 maxTurns 调大（1-500，默认 64），一次性运行也可用 --max-tool-rounds N", self.max_turns))
        })();
        self.busy = false;
        self.flush_supplements();
        self.emit("prompt_end", json!({}));
        match result {
            Ok(m) => Ok(m),
            Err(e) => {
                if self.aborted() {
                    let msg = json!({"role":"assistant","content":[],"stopReason":"aborted"});
                    let _ = self.store.append_message(msg.clone(), None);
                    return Ok(msg);
                }
                self.emit("error", json!({"error":e.clone()}));
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct ScriptModel(Vec<Vec<Value>>);
    impl ModelStream for ScriptModel {
        fn stream(&mut self, _req: &Value) -> Result<Vec<Value>, String> {
            Ok(if self.0.is_empty() { vec![json!({"type":"done","message":{"role":"assistant","content":[{"type":"text","text":"end"}],"stopReason":"stop"}})] } else { self.0.remove(0) })
        }
    }
    struct EchoTools;
    impl ToolExec for EchoTools {
        fn has(&self, name: &str) -> bool {
            name == "bash"
        }
        fn schemas(&self) -> Vec<Value> {
            vec![json!({"name":"bash"})]
        }
        fn execute(&mut self, _n: &str, input: &Value, _cwd: &str) -> Result<Value, String> {
            Ok(json!({"content":[{"type":"text","text":format!("ran {}", input["command"].as_str().unwrap_or(""))}],"isError":false}))
        }
    }
    struct NoEvents;
    impl EventSink for NoEvents {
        fn emit(&mut self, _n: &str, _p: &Value) -> Option<Value> {
            None
        }
    }
    struct StopOnce(bool);
    impl EventSink for StopOnce {
        fn emit(&mut self, n: &str, _p: &Value) -> Option<Value> {
            if n == "before_stop" && !self.0 {
                self.0 = true;
                return Some(json!({"block":true,"reason":"keep going"}));
            }
            None
        }
    }
    fn store() -> SessionStore {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("tango-agent-rs-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        SessionStore::create(&dir, ".", None, None, None, None).unwrap()
    }
    fn done(content: Value, stop: &str) -> Vec<Value> {
        vec![json!({"type":"done","message":{"role":"assistant","content":content,"stopReason":stop,"usage":{"input":10,"output":2}}})]
    }
    #[test]
    fn tool_loop_then_stop() {
        let mut s = store();
        let model = ScriptModel(vec![
            done(json!([{"type":"tool_call","id":"c1","name":"bash","input":{"command":"echo hi"}}]), "tool_use"),
            done(json!([{"type":"text","text":"all done"}]), "stop"),
        ]);
        let mut a = Agent::new(&mut s, model, EchoTools, NoEvents, json!({"id":"m/x","cost":{"input":1,"output":2}}), ".");
        let m = a.prompt("do it", None).unwrap();
        assert_eq!(m["content"][0]["text"], "all done");
        assert!(a.store.messages().iter().any(|m| m["content"].as_array().map(|c| c.iter().any(|b| b["type"] == "tool_result")).unwrap_or(false)));
        assert!(a.total_cost_usd > 0.0);
    }
    #[test]
    fn max_turns_fuse() {
        let mut s = store();
        let loop_forever = done(json!([{"type":"tool_call","id":"c1","name":"bash","input":{"command":"x"}}]), "tool_use");
        let model = ScriptModel(vec![loop_forever.clone(), loop_forever.clone(), loop_forever]);
        let mut a = Agent::new(&mut s, model, EchoTools, NoEvents, json!({"id":"m/x"}), ".");
        a.max_turns = 3;
        let e = a.prompt("loop", None).unwrap_err();
        assert!(e.contains("上限 3"));
    }
    #[test]
    fn stop_hook_continue_capped() {
        let mut s = store();
        let model = ScriptModel(vec![
            done(json!([{"type":"text","text":"one"}]), "stop"),
            done(json!([{"type":"text","text":"two"}]), "stop"),
            done(json!([{"type":"text","text":"three"}]), "stop"),
            done(json!([{"type":"text","text":"four"}]), "stop"),
            done(json!([{"type":"text","text":"five"}]), "stop"),
        ]);
        let mut a = Agent::new(&mut s, model, EchoTools, StopOnce(false), json!({"id":"m/x"}), ".");
        let m = a.prompt("go", None).unwrap();
        assert_eq!(m["content"][0]["text"], "two", "one continue then stop");
    }
    #[test]
    fn abort_returns_aborted_message() {
        struct AbortTools;
        impl ToolExec for AbortTools {
            fn has(&self, _n: &str) -> bool { true }
            fn schemas(&self) -> Vec<Value> { vec![] }
            fn execute(&mut self, _n: &str, _i: &Value, _c: &str) -> Result<Value, String> { Err("boom".into()) }
        }
        let mut s = store();
        let model = ScriptModel(vec![done(json!([{"type":"tool_call","id":"c1","name":"bash","input":{}}]), "tool_use")]);
        let mut a = Agent::new(&mut s, model, AbortTools, NoEvents, json!({"id":"m/x"}), ".");
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        a.abort_signal = Some(flag.clone());
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
        let m = a.prompt("x", None).unwrap();
        assert_eq!(m["stopReason"], "aborted");
    }
    #[test]
    fn content_filter_rewinds_prompt() {
        let mut s = store();
        let model = ScriptModel(vec![done(json!([{"type":"text","text":""}]), "content_filter")]);
        let mut a = Agent::new(&mut s, model, EchoTools, NoEvents, json!({"id":"m/x"}), ".");
        let m = a.prompt("secret", None).unwrap();
        assert_eq!(m["stopReason"], "content_filter");
        assert!(!a.store.messages().iter().any(|m| text_of(m) == "secret"), "prompt left the context");
    }
    #[test]
    fn supplements_flush_before_next_request() {
        let mut s = store();
        let model = ScriptModel(vec![done(json!([{"type":"text","text":"ok"}]), "stop")]);
        let mut a = Agent::new(&mut s, model, EchoTools, NoEvents, json!({"id":"m/x"}), ".");
        a.supplement("extra fact");
        a.prompt("q", None).unwrap();
        assert!(a.store.messages().iter().any(|m| text_of(m) == "（补充）extra fact"));
    }
    #[test]
    fn kept_tail_cuts_on_turn_start() {
        let t = |s: &str| json!({"role": if s.starts_with('u') { "user" } else { "assistant" }, "content":[{"type":"text","text":s.repeat(40)}]});
        let msgs = vec![t("ua"), t("ab"), t("uc"), t("ad")];
        assert_eq!(kept_tail(&msgs, 1_000_000), 4);
        assert_eq!(kept_tail(&msgs, 0), 0);
        let tiny = kept_tail(&msgs, message_tokens(&msgs[2]) + message_tokens(&msgs[3]));
        assert_eq!(tiny, 2);
    }
}
