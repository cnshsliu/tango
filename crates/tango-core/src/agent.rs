//! The agent loop: user message → model → tools → model until the model stops.
//! Mirrors src/core/agent.ts over trait boundaries (model transport, tools, event bus) so the
//! loop runs the same under the serve and under scripted parity tests. The store is shared
//! (Arc<Mutex>): serve reads it from the command thread while a turn runs on its own.
use crate::cost::cost_usd;
use crate::jsstr::len16;
use crate::session::{SessionStore, SUMMARY_OPEN};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub const COMPACT_KEEP_TOKENS: u64 = 20_000;
const MAX_STOP_CONTINUES: u32 = 3;

pub fn message_tokens(m: &Value) -> u64 {
    let mut chars = 0usize;
    for b in m["content"].as_array().unwrap_or(&Vec::new()) {
        match b["type"].as_str().unwrap_or("") {
            "text" | "thinking" => chars += len16(b["text"].as_str().unwrap_or("")),
            "tool_call" => {
                chars += len16(&if b["input"].is_null() {
                    "{}".to_string()
                } else {
                    serde_json::to_string(&b["input"]).unwrap_or_default()
                }) + len16(b["name"].as_str().unwrap_or(""))
            }
            "tool_result" => {
                for c in b["content"].as_array().unwrap_or(&Vec::new()) {
                    chars += if c["type"] == "text" {
                        len16(c["text"].as_str().unwrap_or(""))
                    } else {
                        4000
                    };
                }
            }
            "image" => chars += 4000,
            _ => {}
        }
    }
    (chars as f64 / 3.5).round() as u64
}

fn text_of(m: &Value) -> String {
    m["content"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|b| {
                    if b["type"] == "text" {
                        b["text"].as_str().unwrap_or("")
                    } else {
                        ""
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn is_turn_start(m: &Value) -> bool {
    m["role"] == "user"
        && !m["content"]
            .as_array()
            .map(|a| a.iter().any(|b| b["type"] == "tool_result"))
            .unwrap_or(false)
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

pub fn cwd_missing_message(cwd: &str) -> String {
    format!("工作目录不存在：{cwd}。请选择用过的目录，或输入 /路径（也可 /cd <目录>）。")
}

const COMPACT_TOOL_CHARS: usize = 2000;
const COMPACT_FORMAT: &str = "Use exactly these markdown sections: ## Goal, ## Constraints, ## Progress, ## Key Decisions (with reasons), ## Next Steps, ## Critical Context (exact paths, commands, ids, error messages, numbers). Omit a section only when it is empty. Be dense and factual. This is data for a successor model that will NOT see the original messages, not a reply to a human. Write in the language the user used. The most recent messages stay in context verbatim after this summary, so focus on what came before them.";
const HANDOFF_INSTRUCTION: &str = "Write a handoff brief for ANOTHER session that will continue this work without seeing the messages above. Use these markdown sections: ## Goal, ## Done so far, ## Key decisions (with reasons), ## Files touched (paths and what changed), ## Current state (what works, what is broken, last command results), ## Next steps (ordered, concrete), ## Open questions. Omit empty sections. Be dense and factual; quote exact paths, commands, ids and error messages. Write in the language the user used.";

/// A model failure the loop distinguishes: aborted, a content-policy refusal, anything else.
#[derive(Debug, Clone)]
pub enum ModelError {
    Aborted,
    Blocked { spec_id: String, detail: String },
    Other(String),
}

impl ModelError {
    pub fn message(&self) -> String {
        match self {
            ModelError::Aborted => "aborted".into(),
            ModelError::Blocked { spec_id, detail } => {
                format!("{spec_id}: content policy refusal ({detail})")
            }
            ModelError::Other(m) => m.clone(),
        }
    }
}

pub trait ModelStream: Send {
    /// One request: stream events go to `on_event` (not `done`); returns the final message.
    fn stream(
        &mut self,
        spec: &Value,
        req: &Value,
        abort: &Arc<AtomicBool>,
        on_event: &mut dyn FnMut(&Value),
        on_retry: &mut dyn FnMut(Value),
    ) -> Result<Value, ModelError>;
}
pub trait ToolExec: Send {
    fn has(&self, name: &str) -> bool;
    fn schemas(&self) -> Vec<Value>;
    fn writes(&self, name: &str, input: &Value) -> bool;
    /// `deadline`: when set, a long-running tool (foreground bash) is killed there, whatever
    /// its own timeout — the turn's time budget (`waitGuard.turnMinutes`), so a turn cannot
    /// spend its last minutes inside one call.
    fn execute(
        &mut self,
        name: &str,
        input: &Value,
        cwd: &str,
        session_id: &str,
        abort: &Arc<AtomicBool>,
        deadline: Option<std::time::Instant>,
    ) -> Result<Value, String>;
}
/// The event bus: returns a veto ({block, reason}) when a listener blocks the event. Listeners
/// may rewrite `payload` in place (after_tool: hooks append to the result).
pub trait EventSink: Send {
    fn emit(&mut self, name: &str, payload: &mut Value) -> Option<Value>;
}

/// Messages and requests built from the live context.
pub trait ContextSource: Send {
    fn system_prompt(&self, cwd: &str) -> String;
    fn agents_files(&self, cwd: &str) -> Vec<String>;
    fn redact(&self, content: Value) -> Value;
    /// Background processes that ended in `cwd` since `since_ms` (the last prompt here), as
    /// the message the next prompt is told. None: nothing ended. The live one reads
    /// `crate::bgresults`; the turn's last prompt time is [`ContextSource::mark_prompt`]'s.
    fn background_results(&self, _cwd: &str, _since_ms: u64) -> Option<String> {
        None
    }
}

/// The real context: build_context + AGENTS.md + known secrets.
pub struct LiveContext;
impl ContextSource for LiveContext {
    fn system_prompt(&self, cwd: &str) -> String {
        crate::context::build_context(cwd, None).system_prompt
    }
    fn background_results(&self, cwd: &str, since_ms: u64) -> Option<String> {
        crate::bgresults::announce(cwd, since_ms)
    }
    fn agents_files(&self, cwd: &str) -> Vec<String> {
        crate::context::find_agents_files(cwd)
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    }
    fn redact(&self, content: Value) -> Value {
        let secrets = crate::redact::known_secrets();
        if secrets.is_empty() {
            return content;
        }
        match content {
            Value::Array(a) => Value::Array(
                a.into_iter()
                    .map(|mut b| {
                        if b["type"] == "text" {
                            let t = b["text"].as_str().unwrap_or("").to_string();
                            if secrets.iter().any(|s| t.contains(&s.value)) {
                                b["text"] = json!(crate::redact::redact_text(&t, &secrets));
                            }
                        }
                        b
                    })
                    .collect(),
            ),
            other => other,
        }
    }
}

/// What other threads touch while a turn runs: the abort flag, supplements, hook notes.
#[derive(Default)]
pub struct Inbox {
    supplements: Vec<(String, Vec<Value>, bool)>,
    hook_context: Vec<String>,
    hook_stop: Option<String>,
    busy: bool,
}

impl Inbox {
    pub fn is_busy(&self) -> bool {
        self.busy
    }
    /// What the hooks added with `additionalContext` and the agent has not taken yet (the bus tests read it).
    #[cfg(test)]
    pub fn hook_context_snapshot(&self) -> Vec<String> {
        self.hook_context.clone()
    }
    /// A note delivered verbatim (no "（补充）" prefix) at the next request boundary.
    pub fn push_raw(&mut self, text: &str) {
        self.supplements.push((text.to_string(), vec![], true));
    }
}

pub type Shared<T> = Arc<Mutex<T>>;

pub struct Live {
    pub model: Value,
    pub cwd: String,
    pub effort: Option<String>,
    pub system_suffix: Option<String>,
    pub compact_at: f64,
    /// USD accumulated by prompt() calls in this process
    pub total_cost_usd: f64,
}

pub struct Agent<M: ModelStream, T: ToolExec, E: EventSink, C: ContextSource> {
    pub store: Shared<SessionStore>,
    pub model_stream: M,
    pub tools: T,
    pub events: E,
    pub ctx: C,
    /// settings other threads change mid-session (/model, /cd, /effort, plan mode, /autocompact)
    pub live: Shared<Live>,
    pub max_turns: u32,
    pub retries: Option<f64>,
    /// The wait guard: notes a turn that is waiting, stops one that has run too long
    /// (`crate::waitguard`). `None` turns it off.
    pub wait_guard: Option<crate::waitguard::WaitGuard>,
    pub inbox: Shared<Inbox>,
    pub abort: Arc<AtomicBool>,
    instructions_key: Option<String>,
    prompted: bool,
    ended: bool,
    /// When the last prompt was told about background results (ms); results that ended
    /// after this are news, ones before were already said.
    bg_told_at: u64,
}

impl<M: ModelStream, T: ToolExec, E: EventSink, C: ContextSource> Agent<M, T, E, C> {
    pub fn new(
        store: Shared<SessionStore>,
        model_stream: M,
        tools: T,
        events: E,
        ctx: C,
        model: Value,
        cwd: &str,
    ) -> Self {
        Agent {
            store,
            model_stream,
            tools,
            events,
            ctx,
            live: Arc::new(Mutex::new(Live {
                model,
                cwd: cwd.to_string(),
                effort: None,
                system_suffix: None,
                compact_at: 0.75,
                total_cost_usd: 0.0,
            })),
            max_turns: 64,
            retries: None,
            wait_guard: Some(crate::waitguard::WaitGuard::new(crate::waitguard::Limits::default())),
            inbox: Arc::new(Mutex::new(Inbox::default())),
            abort: Arc::new(AtomicBool::new(false)),
            instructions_key: None,
            prompted: false,
            ended: false,
            // now: results from before this serve started are not news (process_list has them)
            bg_told_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
        }
    }

    fn lv(&self) -> std::sync::MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(|p| p.into_inner())
    }
    pub fn model(&self) -> Value {
        self.lv().model.clone()
    }
    pub fn cwd(&self) -> String {
        self.lv().cwd.clone()
    }
    pub fn total_cost_usd(&self) -> f64 {
        self.lv().total_cost_usd
    }
    fn add_cost(&self, c: f64) {
        self.lv().total_cost_usd += c;
    }

    fn st(&self) -> std::sync::MutexGuard<'_, SessionStore> {
        self.store.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn busy(&self) -> bool {
        self.inbox.lock().unwrap().busy
    }

    pub fn supplement(&self, text: &str, images: Vec<Value>) {
        supplement(&self.inbox, text, images);
    }

    pub fn deliver(&self, text: &str) -> &'static str {
        let mut ib = self.inbox.lock().unwrap();
        if ib.busy {
            ib.supplements.push((text.to_string(), vec![], true));
            "supplement"
        } else {
            drop(ib);
            let _ = self.st().append_message(
                json!({"role":"user","content":[{"type":"text","text":text}]}),
                None,
            );
            "stored"
        }
    }

    pub fn add_context(&self, text: &str) {
        add_context(&self.inbox, text);
    }

    pub fn request_stop(&self, reason: &str) {
        request_stop(&self.inbox, reason);
    }

    pub fn abort(&self) {
        self.abort.store(true, Ordering::Relaxed);
    }

    fn aborted(&self) -> bool {
        self.abort.load(Ordering::Relaxed)
    }

    fn emit(&mut self, name: &str, mut payload: Value) -> (Option<Value>, Value) {
        let v = self.events.emit(name, &mut payload);
        (v, payload)
    }

    fn flush_supplements(&mut self) {
        loop {
            let (ctx, sups) = {
                let mut ib = self.inbox.lock().unwrap();
                (
                    std::mem::take(&mut ib.hook_context),
                    std::mem::take(&mut ib.supplements),
                )
            };
            if ctx.is_empty() && sups.is_empty() {
                return;
            }
            let mut st = self.st();
            for t in ctx {
                let _ = st.append_message(json!({"role":"user","content":[{"type":"text","text":format!("[hook context] {t}")}]}), None);
            }
            for (t, images, raw) in sups {
                let text = if raw { t } else { format!("（补充）{t}") };
                let mut content = vec![json!({"type":"text","text":text})];
                content.extend(images);
                let _ = st.append_message(json!({"role":"user","content":content}), None);
            }
        }
    }

    pub fn set_model(&mut self, model: Value) {
        let id = model["id"].as_str().unwrap_or("").to_string();
        self.lv().model = model;
        let _ = self.st().set_model(&id);
    }

    pub fn set_cwd(&mut self, dir: &str) {
        let old = std::mem::replace(&mut self.lv().cwd, dir.to_string());
        if old != dir {
            self.emit("cwd_changed", json!({"oldCwd": old, "newCwd": dir}));
        }
    }

    /// The session is closing: session_end once, for sessions that prompted; else drop an empty file.
    pub fn end(&mut self, reason: &str) {
        if self.ended {
            return;
        }
        self.ended = true;
        if !self.prompted {
            let _ = self.st().remove_if_empty();
            return;
        }
        self.emit("session_end", json!({"reason": reason}));
    }

    pub fn context_token_estimate(&self) -> u64 {
        self.st().messages().iter().map(message_tokens).sum()
    }
}

pub fn supplement(inbox: &Shared<Inbox>, text: &str, images: Vec<Value>) {
    let t = crate::jsstr::trim(text);
    if !t.is_empty() || !images.is_empty() {
        inbox
            .lock()
            .unwrap()
            .supplements
            .push((t.to_string(), images, false));
    }
}
pub fn add_context(inbox: &Shared<Inbox>, text: &str) {
    let t = crate::jsstr::trim(text);
    if !t.is_empty() {
        inbox.lock().unwrap().hook_context.push(t.to_string());
    }
}
pub fn request_stop(inbox: &Shared<Inbox>, reason: &str) {
    let mut ib = inbox.lock().unwrap();
    if ib.busy && ib.hook_stop.is_none() {
        ib.hook_stop = Some(reason.to_string());
    }
}

fn text_blocks(m: &Value) -> String {
    m["content"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|b| b["type"] == "text")
                .map(|b| b["text"].as_str().unwrap_or(""))
                .collect()
        })
        .unwrap_or_default()
}

impl<M: ModelStream, T: ToolExec, E: EventSink, C: ContextSource> Agent<M, T, E, C> {
    pub(crate) fn stream_model(
        &mut self,
        req: &Value,
        on_event: &mut dyn FnMut(&Value),
    ) -> Result<Value, ModelError> {
        self.stream_model_with(req, on_event, true)
    }

    /// The same, for a request the user did not ask for (the next-message prediction, session
    /// warming): its retries are not news and must not appear in the conversation as if the turn
    /// had failed.
    pub(crate) fn stream_model_quiet(
        &mut self,
        req: &Value,
        on_event: &mut dyn FnMut(&Value),
    ) -> Result<Value, ModelError> {
        self.stream_model_with(req, on_event, false)
    }

    fn stream_model_with(
        &mut self,
        req: &Value,
        on_event: &mut dyn FnMut(&Value),
        announce: bool,
    ) -> Result<Value, ModelError> {
        let retries = self
            .model()
            .get("retries")
            .and_then(Value::as_f64)
            .or(self.retries);
        let mut req = req.clone();
        if let Some(r) = retries {
            req["retries"] = json!(r);
        }
        let abort = self.abort.clone();
        let model = self.model();
        let r = {
            let events = &mut self.events;
            let mut on_retry = |info: Value| {
                if !announce {
                    return;
                }
                let mut p = info;
                events.emit("retry", &mut p);
            };
            self.model_stream
                .stream(&model, &req, &abort, on_event, &mut on_retry)
        };
        r
    }

    fn announce_instructions(&mut self) {
        let files = self.ctx.agents_files(&self.cwd());
        let key = files.join("\n");
        if self.instructions_key.as_deref() == Some(key.as_str()) {
            return;
        }
        self.instructions_key = Some(key);
        self.emit("instructions_loaded", json!({"files": files}));
    }

    fn request(&self) -> Value {
        let (cwd, suffix, effort, model) = {
            let l = self.lv();
            (
                l.cwd.clone(),
                l.system_suffix.clone(),
                l.effort.clone(),
                l.model.clone(),
            )
        };
        let system = self.ctx.system_prompt(&cwd) + suffix.as_deref().unwrap_or("");
        let mut req = json!({
            "system": system,
            "messages": self.st().messages(),
            "tools": self.tools.schemas(),
        });
        if let Some(mt) = model.get("maxTokens").filter(|v| !v.is_null()) {
            req["maxTokens"] = mt.clone();
        }
        if let Some(e) = &effort {
            req["effort"] = json!(e);
        }
        req
    }

    fn take_hook_stop(&self) -> Option<String> {
        self.inbox.lock().unwrap().hook_stop.clone()
    }

    fn hook_stopped(&mut self, reason: &str) -> Value {
        let msg = json!({"role":"assistant","content":[{"type":"text","text":format!("[hook] {reason}")}],"stopReason":"stop"});
        let _ = self.st().append_message(msg.clone(), None);
        self.emit("message", json!({"message": msg.clone()}));
        msg
    }

    /// A note the wait guard wants the model to read: a user message, like the Stop hook's
    /// continue, so the next request carries it and the transcript shows what happened.
    fn append_wait_note(&mut self, text: &str) {
        let _ = self.st().append_message(
            json!({"role":"user","content":[{"type":"text","text":text}]}),
            None,
        );
    }

    /// A look at the clock between round trips: notes go into the conversation, `Some` ends the
    /// turn. The note is written by the caller so it can be the turn's last message.
    fn check_wait_clock(&mut self) -> Option<String> {
        let tick = self.wait_guard.as_mut()?.at(std::time::Instant::now());
        for note in &tick.notes {
            self.append_wait_note(note);
        }
        tick.stop
    }

    fn wait_stopped(&mut self, note: &str) -> Value {
        let msg = json!({"role":"assistant","content":[{"type":"text","text":note}],"stopReason":"stop"});
        let _ = self.st().append_message(msg.clone(), None);
        self.emit("message", json!({"message": msg.clone()}));
        msg
    }

    fn content_filtered(
        &mut self,
        prompt_at: usize,
        message: &Value,
        on_event: &mut dyn FnMut(&Value),
    ) -> Value {
        let text = format!(
            "⚠️ {} 的内容审查拦截了这条提问，没有作答。原文已移出后续上下文（会话文件仍保留，/find 可找回）；改写后重发，或 /model 换一个模型。",
            self.model()["id"].as_str().unwrap_or("")
        );
        let mut note = json!({"role":"assistant"});
        if !message["model"].is_null() {
            note["model"] = message["model"].clone();
        }
        note["content"] = json!([{"type":"text","text":text}]);
        note["stopReason"] = json!("content_filter");
        {
            let mut st = self.st();
            let _ = st.rewind_to(prompt_at.saturating_sub(1));
            let _ = st.append_message(note.clone(), None);
        }
        on_event(&json!({"type":"text","delta":text}));
        note
    }

    fn run_tool(&mut self, call: &Value) -> Value {
        let name = call["name"].as_str().unwrap_or("").to_string();
        let id = call["id"].clone();
        let fail = |text: String| json!({"type":"tool_result","toolCallId":id,"content":[{"type":"text","text":text}],"isError":true});
        if !self.tools.has(&name) {
            return fail(format!("unknown tool: {name}"));
        }
        if !call["input"].is_object() {
            let raw = match &call["input"] {
                Value::String(s) => crate::jsstr::take16(s, 300),
                other => serde_json::to_string(other).unwrap_or_default(),
            };
            return fail(format!(
                "invalid arguments for {name}: expected a JSON object, got {raw}"
            ));
        }
        let (veto, _) = self.emit("before_tool", json!({"call": call}));
        if let Some(v) = veto.filter(|v| v["block"] == json!(true)) {
            let result = json!({"content":[{"type":"text","text":format!("blocked: {}", v["reason"].as_str().unwrap_or(""))}],"isError":true});
            self.emit(
                "after_tool",
                json!({"call": call, "result": result, "ms": 0}),
            );
            return json!({"type":"tool_result","toolCallId":id,"content":result["content"],"isError":true});
        }
        let t0 = std::time::Instant::now();
        let sid = self.st().id.clone();
        let abort = self.abort.clone();
        let deadline = self.wait_guard.as_ref().and_then(|g| g.deadline());
        let mut result = match self
            .tools
            .execute(&name, &call["input"], &self.cwd(), &sid, &abort, deadline)
        {
            Ok(r) => r,
            Err(e) => {
                if self.aborted() {
                    return fail("aborted".into());
                }
                json!({"content":[{"type":"text","text":format!("tool failed: {e}")}],"isError":true})
            }
        };
        result["content"] = self.ctx.redact(result["content"].take());
        let ms = t0.elapsed().as_millis() as u64;
        let (_, payload) = self.emit(
            "after_tool",
            json!({"call": call, "result": result, "ms": ms}),
        );
        let mut result = payload["result"].clone();
        result["content"] = self.ctx.redact(result["content"].take());
        let mut out = json!({"type":"tool_result","toolCallId":id,"content":result["content"]});
        if let Some(e) = result.get("isError").filter(|v| !v.is_null()) {
            out["isError"] = e.clone();
        }
        // the wait guard's look at what came back: a test family failing in a row is told to
        // change method — in this result, where the model reads it next
        let failed = out.get("isError").is_some_and(|v| v == &json!(true));
        if let Some(g) = self.wait_guard.as_mut() {
            for note in g.after_call(&name, &call["input"], failed) {
                if let Some(c) = out["content"].as_array_mut() {
                    c.push(json!({"type":"text","text":note}));
                }
            }
        }
        out
    }
}

impl<M: ModelStream, T: ToolExec, E: EventSink, C: ContextSource> Agent<M, T, E, C> {
    /// Append a user message and loop (model → tools → model) until the model stops.
    pub fn prompt(
        &mut self,
        text: &str,
        images: Vec<Value>,
        display: Option<&str>,
        on_event: &mut dyn FnMut(&Value),
    ) -> Result<Value, ModelError> {
        let cwd = self.cwd();
        if !std::path::Path::new(&cwd).exists() {
            return Err(ModelError::Other(cwd_missing_message(&cwd)));
        }
        self.prompted = true;
        let (veto, _) = self.emit("before_prompt", json!({"text": text}));
        if let Some(v) = veto.filter(|v| v["block"] == json!(true)) {
            return Err(ModelError::Other(format!(
                "prompt blocked by hook: {}",
                v["reason"].as_str().unwrap_or("")
            )));
        }
        // background processes that ended since the last prompt here: said now, before the
        // user's message, so the model reads the result with the request and has nothing to
        // poll for. Its own user message, like a [hook context] note.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if let Some(note) = self.ctx.background_results(&cwd, self.bg_told_at) {
            self.append_wait_note(&note);
            self.bg_told_at = now_ms;
        }
        let mut content = vec![json!({"type":"text","text":text})];
        content.extend(images);
        let prompt_at = {
            let mut st = self.st();
            st.append_message(json!({"role":"user","content":content}), display)
                .map_err(|e| ModelError::Other(e.to_string()))?;
            st.entry_count() - 1
        };
        self.emit("prompt_start", json!({"text": text}));
        // the abort flag is the host's (serve clears it when a turn starts, and only when no
        // interrupt landed since): a prompt that cleared it here could erase a Ctrl+C that
        // arrived between the prompt's dispatch and this line, and a foreground sub-agent
        // sharing the flag would clear its parent's interrupt
        {
            let mut ib = self.inbox.lock().unwrap();
            ib.busy = true;
            ib.hook_stop = None;
        }
        let result = self.prompt_loop(prompt_at, on_event);
        let result = match result {
            Ok(m) => Ok(m),
            Err(e) => {
                if self.aborted() || matches!(e, ModelError::Aborted) {
                    let msg = json!({"role":"assistant","content":[],"stopReason":"aborted"});
                    let _ = self.st().append_message(msg.clone(), None);
                    Ok(msg)
                } else if let ModelError::Blocked { .. } = e {
                    let _ = self.st().rewind_to(prompt_at.saturating_sub(1));
                    Err(e)
                } else {
                    self.emit("error", json!({"error": e.message()}));
                    Err(e)
                }
            }
        };
        self.inbox.lock().unwrap().busy = false;
        self.flush_supplements();
        self.emit("prompt_end", json!({}));
        result
    }

    fn prompt_loop(
        &mut self,
        prompt_at: usize,
        on_event: &mut dyn FnMut(&Value),
    ) -> Result<Value, ModelError> {
        let mut continued = 0u32;
        if let Some(g) = self.wait_guard.as_mut() {
            g.start();
        }
        for _turn in 0..self.max_turns {
            self.announce_instructions();
            self.flush_supplements();
            self.compact_if_needed();
            if let Some(reason) = self.take_hook_stop() {
                return Ok(self.hook_stopped(&reason));
            }
            if let Some(note) = self.check_wait_clock() {
                return Ok(self.wait_stopped(&note));
            }
            let req = self.request();
            let model = self.model();
            self.emit("before_request", json!({"req": req, "model": model}));
            let message = self.stream_model(&req, on_event)?;
            self.st()
                .append_message(message.clone(), None)
                .map_err(|e| ModelError::Other(e.to_string()))?;
            let message = if message["stopReason"] == "content_filter" {
                self.content_filtered(prompt_at, &message, on_event)
            } else {
                message
            };
            self.emit("message", json!({"message": message.clone()}));
            let usage = if message["usage"].is_object() {
                message["usage"].clone()
            } else {
                json!({"input":0,"output":0})
            };
            let cost = cost_usd(&self.model(), &usage);
            self.add_cost(cost);
            self.emit("turn_end", json!({"stopReason": message["stopReason"].as_str().unwrap_or("stop"), "usage": usage, "costUsd": cost}));
            let calls: Vec<Value> = message["content"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter(|b| b["type"] == "tool_call")
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            if calls.is_empty() {
                let (keep, _) = self.emit(
                    "before_stop",
                    json!({"message": message, "continued": continued > 0}),
                );
                let keep = keep.filter(|v| v["block"] == json!(true));
                if keep.is_none() || continued >= MAX_STOP_CONTINUES || self.aborted() {
                    return Ok(message);
                }
                continued += 1;
                let reason = keep.unwrap()["reason"].as_str().unwrap_or("").to_string();
                let _ = self.st().append_message(json!({"role":"user","content":[{"type":"text","text":format!("[Stop hook] {reason}")}]}), None);
                continue;
            }
            let mut results: Vec<Value> = Vec::new();
            let mut wait_notes: Vec<String> = Vec::new();
            for call in &calls {
                // an interrupt ends the turn now: the calls behind the interrupted one never run
                if self.aborted() {
                    results.push(json!({
                        "type": "tool_result",
                        "toolCallId": call["id"],
                        "content": [{"type": "text", "text": "aborted"}],
                        "isError": true
                    }));
                    continue;
                }
                if let Some(g) = self.wait_guard.as_mut() {
                    wait_notes.extend(g.before_call(
                        call["name"].as_str().unwrap_or(""),
                        &call["input"],
                    ));
                }
                results.push(self.run_tool(call));
            }
            let _ = self
                .st()
                .append_message(json!({"role":"user","content":results}), None);
            // after the results, never between them: the tool protocol wants the results to
            // follow the assistant message that asked for them
            for note in wait_notes {
                self.append_wait_note(&note);
            }
            if self.aborted() {
                return Ok(json!({"role":"assistant","content":[],"stopReason":"aborted"}));
            }
            if let Some(reason) = self.take_hook_stop() {
                return Ok(self.hook_stopped(&reason));
            }
        }
        Err(ModelError::Other(format!("单轮工具循环已达上限 {} 次（防失控保险丝）。进度已保存：发一句\"继续\"可接着做；长任务可在 ~/.tango/config.json 把 maxTurns 调大（1-500，默认 64），一次性运行也可用 --max-tool-rounds N", self.max_turns)))
    }

    /// A side question with the current context, without tools or session writes.
    pub fn ask(
        &mut self,
        text: &str,
        on_event: &mut dyn FnMut(&Value),
    ) -> Result<Value, ModelError> {
        self.ask_with(text, on_event, true)
    }

    /// The same for a question the user never asked (session warming, the goal's done-check):
    /// its retries would be news from nowhere.
    pub fn ask_quiet(&mut self, text: &str) -> Result<Value, ModelError> {
        self.ask_with(text, &mut |_| {}, false)
    }

    fn ask_with(
        &mut self,
        text: &str,
        on_event: &mut dyn FnMut(&Value),
        announce: bool,
    ) -> Result<Value, ModelError> {
        let mut messages = self.st().messages();
        messages.push(json!({"role":"user","content":[{"type":"text","text":text}]}));
        let mut req = json!({"system": self.ctx.system_prompt(&self.cwd()), "messages": messages, "tools": []});
        if let Some(mt) = self.model().get("maxTokens").filter(|v| !v.is_null()) {
            req["maxTokens"] = mt.clone();
        }
        let streamed = if announce {
            self.stream_model(&req, on_event)
        } else {
            self.stream_model_quiet(&req, on_event)
        };
        match streamed {
            Ok(message) => {
                let usage = if message["usage"].is_object() {
                    message["usage"].clone()
                } else {
                    json!({"input":0,"output":0})
                };
                let cost = cost_usd(&self.model(), &usage);
                self.add_cost(cost);
                self.emit("turn_end", json!({"stopReason": message["stopReason"].as_str().unwrap_or("stop"), "usage": usage, "costUsd": cost}));
                Ok(message)
            }
            Err(e) => {
                if self.aborted() || matches!(e, ModelError::Aborted) {
                    return Ok(json!({"role":"assistant","content":[],"stopReason":"aborted"}));
                }
                self.emit("error", json!({"error": e.message()}));
                Err(e)
            }
        }
    }

    /// Flatten the conversation to plain text for the summarizer call.
    fn transcript(&self, messages: &[Value], tool_chars: usize) -> String {
        let mut lines: Vec<String> = Vec::new();
        for m in messages {
            let role = m["role"].as_str().unwrap_or("");
            for b in m["content"].as_array().unwrap_or(&Vec::new()) {
                match b["type"].as_str().unwrap_or("") {
                    "text" => lines.push(format!("{role}: {}", b["text"].as_str().unwrap_or(""))),
                    "tool_call" => {
                        let input = if b["input"].is_null() {
                            "{}".to_string()
                        } else {
                            serde_json::to_string(&b["input"]).unwrap_or_default()
                        };
                        lines.push(format!(
                            "assistant called {}: {}",
                            b["name"].as_str().unwrap_or(""),
                            crate::jsstr::take16(&input, 400)
                        ));
                    }
                    "tool_result" => {
                        let body: Vec<&str> = b["content"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .map(|c| {
                                        if c["type"] == "text" {
                                            c["text"].as_str().unwrap_or("")
                                        } else {
                                            "[image]"
                                        }
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let body = crate::jsstr::take16(&body.join("\n"), tool_chars);
                        lines.push(format!(
                            "tool result{}: {body}",
                            if b["isError"] == json!(true) {
                                " (error)"
                            } else {
                                ""
                            }
                        ));
                    }
                    _ => {}
                }
            }
        }
        let cap = (self.model()["contextWindow"].as_f64().unwrap_or(128_000.0) * 0.6 * 3.5).round()
            as usize;
        let all = lines.join("\n");
        let n = crate::jsstr::len16(&all);
        let keep = cap.max(60_000);
        if n > keep {
            crate::jsstr::slice16(&all, n - keep, n)
        } else {
            all
        }
    }

    fn summarize(
        &mut self,
        system: &str,
        text: String,
        max_tokens: u64,
    ) -> Result<String, ModelError> {
        let req = json!({"system": system, "messages": [{"role":"user","content":[{"type":"text","text":text}]}], "tools": [], "maxTokens": max_tokens});
        let m = self.stream_model(&req, &mut |_| {})?;
        Ok(text_blocks(&m))
    }

    /// Summarize older context and keep the latest ~COMPACT_KEEP_TOKENS verbatim.
    pub fn compact(&mut self, trigger: &str) -> Result<bool, ModelError> {
        let messages = self.st().messages();
        if messages.len() < 4 {
            return Ok(false);
        }
        let (veto, _) = self.emit("before_compact", json!({"trigger": trigger}));
        if veto.map(|v| v["block"] == json!(true)).unwrap_or(false) {
            return Ok(false);
        }
        let has_prev =
            messages[0]["role"] == "user" && text_of(&messages[0]).starts_with(SUMMARY_OPEN);
        let body: Vec<Value> = if has_prev {
            messages[1..].to_vec()
        } else {
            messages.clone()
        };
        let window = self.model()["contextWindow"].as_f64().unwrap_or(128_000.0);
        let budget = COMPACT_KEEP_TOKENS.min((window * 0.25).round() as u64);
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
        let prev = if has_prev {
            self.st().last_summary()
        } else {
            None
        };
        let transcript = self.transcript(&older, COMPACT_TOOL_CHARS);
        let text = match prev {
            Some(p) => format!("<previous summary>\n{p}\n</previous summary>\n\n{transcript}\n\nAbove is the summary from the previous compaction, followed by the conversation since then. Write an updated summary: keep everything from the previous one that still matters, fold in the new messages, drop what is obsolete. {COMPACT_FORMAT}"),
            None => format!("{transcript}\n\nSummarize the conversation above. {COMPACT_FORMAT}"),
        };
        let summary =
            self.summarize("You summarize conversations for other models.", text, 4000)?;
        let summary = crate::jsstr::trim(&summary).to_string();
        if summary.is_empty() {
            return Ok(false);
        }
        let _ = self.st().compact(&summary, keep);
        self.emit(
            "after_compact",
            json!({"trigger": trigger, "summary": summary}),
        );
        Ok(true)
    }

    fn compact_if_needed(&mut self) {
        let compact_at = self.lv().compact_at;
        if compact_at <= 0.0 {
            return;
        }
        let window = self.model()["contextWindow"].as_f64().unwrap_or(128_000.0);
        if self.context_token_estimate() as f64 >= window * compact_at {
            let _ = self.compact("auto");
        }
    }

    /// Tool-free brief of `messages` for another session ('' when there is nothing to hand over).
    pub fn handoff_brief(
        &mut self,
        messages: &[Value],
        note: Option<&str>,
    ) -> Result<String, ModelError> {
        if messages.is_empty() {
            return Ok(String::new());
        }
        let steer = note
            .map(crate::jsstr::trim)
            .filter(|n| !n.is_empty())
            .map(|n| format!("\n\nThe user's note for the next session: {n}"))
            .unwrap_or_default();
        let text = format!(
            "{}\n\n{HANDOFF_INSTRUCTION}{steer}",
            self.transcript(messages, 600)
        );
        let brief = self.summarize(
            "You write handoff briefs so another model session can continue unfinished work.",
            text,
            2000,
        )?;
        Ok(crate::jsstr::trim(&brief).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct ScriptModel(Vec<Value>);
    impl ModelStream for ScriptModel {
        fn stream(
            &mut self,
            _s: &Value,
            _req: &Value,
            _a: &Arc<AtomicBool>,
            _e: &mut dyn FnMut(&Value),
            _r: &mut dyn FnMut(Value),
        ) -> Result<Value, ModelError> {
            Ok(if self.0.is_empty() {
                json!({"role":"assistant","content":[{"type":"text","text":"end"}],"stopReason":"stop"})
            } else {
                self.0.remove(0)
            })
        }
    }
    struct EchoTools(bool);
    impl ToolExec for EchoTools {
        fn has(&self, name: &str) -> bool {
            name == "bash"
        }
        fn schemas(&self) -> Vec<Value> {
            vec![json!({"name":"bash"})]
        }
        fn writes(&self, _n: &str, _i: &Value) -> bool {
            true
        }
        fn execute(
            &mut self,
            _n: &str,
            input: &Value,
            _cwd: &str,
            _s: &str,
            abort: &Arc<AtomicBool>,
            _deadline: Option<std::time::Instant>,
        ) -> Result<Value, String> {
            if self.0 {
                abort.store(true, Ordering::Relaxed);
                return Err("boom".into());
            }
            Ok(
                json!({"content":[{"type":"text","text":format!("ran {}", input["command"].as_str().unwrap_or(""))}],"isError":false}),
            )
        }
    }
    struct Bus(Option<bool>);
    impl EventSink for Bus {
        fn emit(&mut self, n: &str, _p: &mut Value) -> Option<Value> {
            if n == "before_stop" && self.0 == Some(false) {
                self.0 = Some(true);
                return Some(json!({"block":true,"reason":"keep going"}));
            }
            None
        }
    }
    /// A sink that remembers which events passed, for questions about what the UI was told.
    #[derive(Clone, Default)]
    struct Names(Arc<Mutex<Vec<String>>>);
    impl EventSink for Names {
        fn emit(&mut self, n: &str, _p: &mut Value) -> Option<Value> {
            self.0.lock().unwrap().push(n.to_string());
            None
        }
    }
    /// Answers at once, but first asks for one retry: the shape of a request that hits a
    /// transient failure.
    struct RetryModel;
    impl ModelStream for RetryModel {
        fn stream(
            &mut self,
            _s: &Value,
            _req: &Value,
            _a: &Arc<AtomicBool>,
            _e: &mut dyn FnMut(&Value),
            r: &mut dyn FnMut(Value),
        ) -> Result<Value, ModelError> {
            r(json!({"attempt": 1, "max": 10, "reason": "HTTP 503", "delayMs": 1}));
            Ok(done(json!([{"type":"text","text":"ok"}]), "stop"))
        }
    }
    struct NoCtx;
    impl ContextSource for NoCtx {
        fn system_prompt(&self, _c: &str) -> String {
            String::new()
        }
        fn agents_files(&self, _c: &str) -> Vec<String> {
            vec![]
        }
        fn redact(&self, c: Value) -> Value {
            c
        }
    }
    /// A context with background results of its own: what the live one reads from
    /// `bgresults`, in the order a test hands them over.
    struct BgCtx(Arc<Mutex<Vec<(u64, Option<String>)>>>);
    impl ContextSource for BgCtx {
        fn system_prompt(&self, _c: &str) -> String {
            String::new()
        }
        fn agents_files(&self, _c: &str) -> Vec<String> {
            vec![]
        }
        fn redact(&self, c: Value) -> Value {
            c
        }
        fn background_results(&self, _c: &str, since: u64) -> Option<String> {
            let mut q = self.0.lock().unwrap();
            let at = q.iter().position(|(t, _)| *t > since)?;
            let (t, note) = q.remove(at);
            note.map(|n| (t, n)).map(|(_, n)| n)
        }
    }
    fn store() -> Shared<SessionStore> {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tango-agent-rs-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Arc::new(Mutex::new(
            SessionStore::create(&dir, ".", None, None, None, None).unwrap(),
        ))
    }
    fn done(content: Value, stop: &str) -> Value {
        json!({"role":"assistant","content":content,"stopReason":stop,"usage":{"input":10,"output":2}})
    }
    fn agent(
        model: ScriptModel,
        tools: EchoTools,
        bus: Bus,
    ) -> Agent<ScriptModel, EchoTools, Bus, NoCtx> {
        Agent::new(
            store(),
            model,
            tools,
            bus,
            NoCtx,
            json!({"id":"m/x","cost":{"input":1,"output":2}}),
            ".",
        )
    }
    #[test]
    fn tool_loop_then_stop() {
        let model = ScriptModel(vec![
            done(
                json!([{"type":"tool_call","id":"c1","name":"bash","input":{"command":"echo hi"}}]),
                "tool_use",
            ),
            done(json!([{"type":"text","text":"all done"}]), "stop"),
        ]);
        let mut a = agent(model, EchoTools(false), Bus(None));
        let m = a.prompt("do it", vec![], None, &mut |_| {}).unwrap();
        assert_eq!(m["content"][0]["text"], "all done");
        assert!(a
            .store
            .lock()
            .unwrap()
            .messages()
            .iter()
            .any(|m| m["content"]
                .as_array()
                .map(|c| c.iter().any(|b| b["type"] == "tool_result"))
                .unwrap_or(false)));
        assert!(a.total_cost_usd() > 0.0);
    }
    #[test]
    fn max_turns_fuse() {
        let l = done(
            json!([{"type":"tool_call","id":"c1","name":"bash","input":{"command":"x"}}]),
            "tool_use",
        );
        let mut a = agent(
            ScriptModel(vec![l.clone(), l.clone(), l]),
            EchoTools(false),
            Bus(None),
        );
        a.max_turns = 3;
        let e = a.prompt("loop", vec![], None, &mut |_| {}).unwrap_err();
        assert!(e.message().contains("上限 3"));
    }
    fn wait_guard(sleep: f64, repeats: u32) -> crate::waitguard::WaitGuard {
        crate::waitguard::WaitGuard::new(crate::waitguard::Limits {
            sleep_seconds: sleep,
            minutes: 0.0,
            repeats,
            turn_minutes: 0.0,
        })
    }

    fn said(a: &Agent<ScriptModel, EchoTools, Bus, NoCtx>, needle: &str) -> bool {
        a.store
            .lock()
            .unwrap()
            .messages()
            .iter()
            .any(|m| text_of(m).contains(needle))
    }

    #[test]
    fn wait_guard_notes_a_sleeping_turn() {
        let model = ScriptModel(vec![
            done(
                json!([{"type":"tool_call","id":"c1","name":"bash","input":{"command":"sleep 300"}}]),
                "tool_use",
            ),
            done(json!([{"type":"text","text":"done"}]), "stop"),
        ]);
        let mut a = agent(model, EchoTools(false), Bus(None));
        a.wait_guard = Some(wait_guard(30.0, 0));
        a.prompt("watch the queue", vec![], None, &mut |_| {}).unwrap();
        let msgs = a.store.lock().unwrap().messages();
        let note = msgs
            .iter()
            .position(|m| text_of(m).contains("[wait guard]"))
            .expect("the guard spoke");
        let results = msgs
            .iter()
            .position(|m| m["content"][0]["type"] == "tool_result")
            .expect("the tool ran");
        assert!(results < note, "the note follows the tool results, never splits them");
        assert!(text_of(&msgs[note]).contains("background"), "{}", text_of(&msgs[note]));
    }

    #[test]
    fn wait_guard_notes_a_poll_loop() {
        let call = |id: &str| {
            done(
                json!([{"type":"tool_call","id":id,"name":"bash","input":{"command":"gh run view 1"}}]),
                "tool_use",
            )
        };
        let model = ScriptModel(vec![call("c1"), call("c2"), call("c3"),
            done(json!([{"type":"text","text":"still queued"}]), "stop")]);
        let mut a = agent(model, EchoTools(false), Bus(None));
        a.wait_guard = Some(wait_guard(0.0, 3));
        a.prompt("watch it", vec![], None, &mut |_| {}).unwrap();
        assert!(said(&a, "3 times in a row"), "the third poll is named");
    }

    #[test]
    fn wait_guard_stops_a_turn_over_budget() {
        let model = ScriptModel(vec![done(json!([{"type":"text","text":"never asked"}]), "stop")]);
        let mut a = agent(model, EchoTools(false), Bus(None));
        // a budget so small the first look at the clock is already past it
        a.wait_guard = Some(crate::waitguard::WaitGuard::new(crate::waitguard::Limits {
            sleep_seconds: 0.0,
            minutes: 0.0,
            repeats: 0,
            turn_minutes: 1e-9,
        }));
        let m = a.prompt("x", vec![], None, &mut |_| {}).unwrap();
        assert_eq!(m["stopReason"], "stop");
        assert!(text_of(&m).contains("stops here"), "{}", text_of(&m));
        assert!(text_of(&m).contains("continue"));
    }

    /// A prediction or a keep-alive is not the user's turn: when it retries, nothing is said.
    /// A turn's own request still says so — a retry line is how a slow or failing provider is
    /// explained.
    #[test]
    fn a_background_request_never_says_it_retried() {
        let seen = Names::default();
        let names = seen.clone();
        let count = |n: &str| names.0.lock().unwrap().iter().filter(|e| *e == n).count();
        let mut a = Agent::new(
            store(),
            RetryModel,
            EchoTools(false),
            seen,
            NoCtx,
            json!({"id":"m/x","cost":{"input":1,"output":2}}),
            ".",
        );
        a.ask_quiet("predict my next line").unwrap();
        assert_eq!(count("retry"), 0, "a background request's retries stay out of the way");
        a.ask("what is this?", &mut |_| {}).unwrap();
        assert_eq!(count("retry"), 1, "a question the user asked shows its retry");
        a.prompt("do it", vec![], None, &mut |_| {}).unwrap();
        assert_eq!(count("retry"), 2);
    }

    /// A background process that ended is told at the next prompt, before the user's message,
    /// once — so the model never has to poll for it.
    #[test]
    fn a_background_result_is_announced_at_the_next_prompt_once() {
        let pending = Arc::new(Mutex::new(vec![] as Vec<(u64, Option<String>)>));
        let mut a = Agent::new(
            store(),
            ScriptModel(vec![]),
            EchoTools(false),
            Bus(None),
            BgCtx(pending.clone()),
            json!({"id":"m/x","cost":{"input":1,"output":2}}),
            ".",
        );
        a.bg_told_at = 100;
        // one ended at 150 (news, after the last prompt at 100), one at 50 (already said)
        *pending.lock().unwrap() = vec![(150, Some("[background results] p1 pid 1 · exit 0 · gh run watch 9".into()))];
        a.prompt("what did CI say?", vec![], None, &mut |_| {}).unwrap();
        let msgs = a.store.lock().unwrap().messages();
        let note_at = msgs
            .iter()
            .position(|m| text_of(m).starts_with("[background results]"))
            .expect("the result was said");
        let ask_at = msgs
            .iter()
            .position(|m| text_of(m) == "what did CI say?")
            .expect("the user's message");
        assert!(note_at < ask_at, "before the user's message");
        assert!(a.bg_told_at >= 150, "the prompt remembers what it told");
        // nothing new: the next prompt is told nothing
        a.prompt("and now?", vec![], None, &mut |_| {}).unwrap();
        let msgs = a.store.lock().unwrap().messages();
        assert_eq!(
            msgs.iter().filter(|m| text_of(m).starts_with("[background results]")).count(),
            1,
            "said once"
        );
    }

    /// A test family failing in a row: the note rides on the failing tool result itself,
    /// where the model reads it next — not in the next round trip.
    #[test]
    fn wait_guard_tells_a_failing_test_loop_to_change_method() {
        /// Fails every call, without aborting (EchoTools(true) sets the abort flag)
        struct Fails;
        impl ToolExec for Fails {
            fn has(&self, name: &str) -> bool {
                name == "bash"
            }
            fn schemas(&self) -> Vec<Value> {
                vec![json!({"name":"bash"})]
            }
            fn writes(&self, _n: &str, _i: &Value) -> bool {
                true
            }
            fn execute(
                &mut self,
                _n: &str,
                _i: &Value,
                _c: &str,
                _s: &str,
                _a: &Arc<AtomicBool>,
                _d: Option<std::time::Instant>,
            ) -> Result<Value, String> {
                Ok(json!({"content":[{"type":"text","text":"test result: FAILED"}],"isError":true}))
            }
        }
        let call = |i: &str| {
            done(
                json!([{"type":"tool_call","id":i,"name":"bash","input":{"command":"cargo test -p x"}}]),
                "tool_use",
            )
        };
        let script: Vec<Value> = (1..=5)
            .map(|i| call(&format!("c{i}")))
            .chain(std::iter::once(done(json!([{"type":"text","text":"stopped"}]), "stop")))
            .collect();
        let mut a = Agent::new(
            store(),
            ScriptModel(script),
            Fails,
            Bus(None),
            NoCtx,
            json!({"id":"m/x","cost":{"input":1,"output":2}}),
            ".",
        );
        a.wait_guard = Some(wait_guard(0.0, 0));
        a.prompt("fix the test", vec![], None, &mut |_| {}).unwrap();
        let msgs = a.store.lock().unwrap().messages();
        let needle = "has failed 4 times in a row";
        let hits: Vec<usize> = msgs
            .iter()
            .enumerate()
            .filter(|(_, m)| serde_json::to_string(m).unwrap().contains(needle))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(hits.len(), 1, "said on the fourth result, once: {hits:?}");
        let at = hits[0];
        assert!(
            msgs[at]["content"].as_array().is_some_and(|c| c.iter().any(|b| b["type"] == "tool_result")),
            "the note rides on the tool result: {}",
            msgs[at]
        );
        assert!(msgs[at + 1..].iter().any(|m| text_of(m) == "stopped"), "and the turn went on");
    }

    #[test]
    fn wait_guard_off_is_silent() {
        let model = ScriptModel(vec![
            done(
                json!([{"type":"tool_call","id":"c1","name":"bash","input":{"command":"sleep 300"}}]),
                "tool_use",
            ),
            done(json!([{"type":"text","text":"done"}]), "stop"),
        ]);
        let mut a = agent(model, EchoTools(false), Bus(None));
        a.wait_guard = None;
        a.prompt("x", vec![], None, &mut |_| {}).unwrap();
        assert!(!said(&a, "[wait guard]"));
    }

    #[test]
    fn stop_hook_continue_capped() {
        let msgs = ["one", "two", "three"]
            .iter()
            .map(|t| done(json!([{"type":"text","text":t}]), "stop"))
            .collect();
        let mut a = agent(ScriptModel(msgs), EchoTools(false), Bus(Some(false)));
        let m = a.prompt("go", vec![], None, &mut |_| {}).unwrap();
        assert_eq!(m["content"][0]["text"], "two", "one continue then stop");
    }
    #[test]
    fn abort_returns_aborted_message() {
        let model = ScriptModel(vec![done(
            json!([{"type":"tool_call","id":"c1","name":"bash","input":{}}]),
            "tool_use",
        )]);
        let mut a = agent(model, EchoTools(true), Bus(None));
        let m = a.prompt("x", vec![], None, &mut |_| {}).unwrap();
        assert_eq!(m["stopReason"], "aborted");
    }
    #[test]
    fn content_filter_rewinds_prompt() {
        let mut a = agent(
            ScriptModel(vec![done(
                json!([{"type":"text","text":""}]),
                "content_filter",
            )]),
            EchoTools(false),
            Bus(None),
        );
        let mut streamed = vec![];
        let m = a
            .prompt("secret", vec![], None, &mut |e| streamed.push(e.clone()))
            .unwrap();
        assert_eq!(m["stopReason"], "content_filter");
        assert!(
            !a.store
                .lock()
                .unwrap()
                .messages()
                .iter()
                .any(|m| text_of(m) == "secret"),
            "prompt left the context"
        );
        assert_eq!(streamed.len(), 1);
    }
    #[test]
    fn supplements_flush_before_next_request() {
        let mut a = agent(
            ScriptModel(vec![done(json!([{"type":"text","text":"ok"}]), "stop")]),
            EchoTools(false),
            Bus(None),
        );
        a.supplement("extra fact", vec![]);
        a.prompt("q", vec![], None, &mut |_| {}).unwrap();
        assert!(a
            .store
            .lock()
            .unwrap()
            .messages()
            .iter()
            .any(|m| text_of(m) == "（补充）extra fact"));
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
