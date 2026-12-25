//! `tango acp`: the Agent Client Protocol face of tango.
//!
//! One ACP connection is one tango session. The adapter is a thin process in the middle:
//!
//! ```text
//! editor ── JSON-RPC (ACP v1) ──▶ tango acp ── serve JSONL ──▶ tango serve ──▶ model
//! ```
//!
//! It knows no agent: a prompt becomes a `prompt` command, a token delta a `agent_message_chunk`,
//! a tool result a `tool_call_update`. What it decides is the mapping — which is [`Adapter`], a
//! state machine that reads protocol messages and serve frames and returns [`Intent`]s. The IO
//! shell in `main.rs` is the only part that touches stdin, the client and the child process, so
//! the mapping is testable byte for byte (see the tests at the bottom of this file).
use serde_json::{Value, json};
use std::collections::HashMap;
use tango_client::frame::{Frame, Hello, ToolResult};
use tango_core::serve::VERSION;
use wire::*;

pub mod wire;

/// What the adapter asks its shell to do. The shell owns the client and the serve child; the
/// adapter owns the meaning.
#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    /// one line to the ACP client
    ToClient(String),
    /// run a prompt through serve (the shell records the serve id)
    Prompt {
        acp_id: Value,
        text: String,
        images: Vec<String>,
    },
    /// `serve` command with no answer of its own
    Serve {
        name: &'static str,
        extra: Vec<(&'static str, Value)>,
    },
    /// `history` — the answer replays as session updates (load)
    History,
    /// `compact` — the answer ends the `acp_id` turn
    Compact { acp_id: Value },
    /// start (or replace) the serve child; `resume` opens an existing session
    Spawn {
        resume: Option<String>,
        cwd: Option<String>,
    },
    /// ask the child to shut down before it is replaced
    StopServe,
}

/// What a serve command's answer means, kept by the shell next to the id `command` returned.
#[derive(Debug, Clone, PartialEq)]
pub enum Pending {
    Prompt { acp_id: Value },
    Compact { acp_id: Value },
    History,
    Ignored,
}

/// Why the child was spawned: the ACP request waiting for its `hello`.
#[derive(Debug, Clone, PartialEq)]
enum SpawnAsk {
    New { acp_id: Value },
    Load { acp_id: Value, session: String },
    Resume { acp_id: Value, session: String },
}

/// The ACP modes the adapter offers, mapped to serve's permission modes and plan mode.
pub const MODES: [(&str, &str, &str); 4] = [
    ("default", "Default", "Ask before a tool runs"),
    ("auto", "Auto", "Run tools without asking"),
    ("readonly", "Read-only", "No writes, no shell"),
    ("plan", "Plan", "Research and plan; change nothing"),
];

/// The slash commands the adapter advertises and handles itself.
const COMMANDS: [(&str, &str); 1] = [("compact", "Compact the conversation to free context")];

/// A turn in flight: the ids its chunks carry, and whether the client asked to cancel it.
#[derive(Debug, Clone, Default, PartialEq)]
struct Turn {
    message: String,
    thought: String,
    cancelled: bool,
}

/// One tool call the client has been told about.
#[derive(Debug, Clone, Default, PartialEq)]
struct Call {
    /// the arguments as the model is still writing them
    args: String,
    started: bool,
}

/// The protocol mapping. Feed it what came in, then do what it returned.
#[derive(Default)]
pub struct Adapter {
    session: Option<String>,
    /// serve's own mode as the last hello said (`confirm`, `auto`, `readonly`)
    mode: Option<String>,
    cwd: Option<String>,
    /// the client advertised `session.notices`: notices go out as `session/update: notice`
    notices: bool,
    turn: Option<Turn>,
    calls: HashMap<String, Call>,
    spawn: Option<SpawnAsk>,
    /// a load waiting for its history: the replay goes out, then the answer
    loading: Option<Value>,
    /// the number of the last request we sent; ids are `tango-N` on the wire
    next_req: u64,
    next_msg: u64,
    /// the client's answer to a permission ask: our request id → the serve request it answers
    perms: HashMap<String, u64>,
    /// our request id → the serve request, for a cancel to answer
    perms_by_serve: HashMap<u64, String>,
    /// where an image a client sends is written (the shell owns the disk; a test owns nothing)
    images: Option<Box<dyn FnMut(&str, &str) -> Option<String> + Send>>,
}

impl std::fmt::Debug for Adapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // the image sink is a closure; the rest is what a diagnosis needs
        f.debug_struct("Adapter")
            .field("session", &self.session)
            .field("turn", &self.turn)
            .finish_non_exhaustive()
    }
}

impl Adapter {
    pub fn new() -> Adapter {
        Adapter::default()
    }

    /// With a place to put images a client sends (`data`, `mimeType` → the path written).
    pub fn with_images(sink: Box<dyn FnMut(&str, &str) -> Option<String> + Send>) -> Adapter {
        Adapter { images: Some(sink), ..Adapter::default() }
    }

    /// One message from the client (a line it wrote).
    pub fn on_client(&mut self, line: &str) -> Vec<Intent> {
        let Some(msg) = wire::parse(line) else {
            return vec![Intent::ToClient(error(&Value::Null, INVALID_PARAMS, "not JSON-RPC"))];
        };
        match msg {
            Incoming::Request { id, method, params } => self.on_request(id, &method, params),
            Incoming::Notification { method, params } => self.on_notification(&method, params),
            Incoming::Response { id, outcome } => self.on_response(id, outcome),
        }
    }

    fn on_request(&mut self, id: Value, method: &str, params: Value) -> Vec<Intent> {
        match method {
            "initialize" => {
                self.notices = params["clientCapabilities"]["session"]["notices"].is_object();
                let asked = params["protocolVersion"].as_u64();
                vec![Intent::ToClient(result(
                    &id,
                    json!({
                        // v1 is the only one this adapter speaks; a client that asked for
                        // something else reads this and decides whether it can go on
                        "protocolVersion": 1,
                        "agentCapabilities": {
                            "loadSession": true,
                            "promptCapabilities": {"image": true, "audio": false, "embeddedContext": false},
                            "sessionCapabilities": {"list": {}, "resume": {}},
                        },
                        "authMethods": [],
                        "agentInfo": {"name": "tango", "title": "Tango", "version": VERSION},
                        "_meta": {"tango": {"askedProtocolVersion": asked}},
                    }),
                ))]
            }
            "session/new" => {
                let cwd = params["cwd"].as_str().map(String::from);
                let cwd = match cwd {
                    Some(c) if c.starts_with('/') || c.contains(":\\") => c,
                    _ => {
                        return vec![Intent::ToClient(error(
                            &id,
                            INVALID_PARAMS,
                            "session/new needs an absolute cwd",
                        ))]
                    }
                };
                self.spawn = Some(SpawnAsk::New { acp_id: id });
                self.cwd = Some(cwd.clone());
                let mut out = Vec::new();
                if self.session.is_some() {
                    // one session per connection: the old child goes, the new one opens
                    self.session = None;
                    out.push(Intent::StopServe);
                }
                out.push(Intent::Spawn { resume: None, cwd: Some(cwd) });
                out
            }
            "session/load" | "session/resume" => {
                let Some(session) = params["sessionId"].as_str().map(String::from) else {
                    return vec![Intent::ToClient(error(&id, INVALID_PARAMS, "no sessionId"))];
                };
                let cwd = params["cwd"].as_str().map(String::from);
                self.spawn = Some(if method == "session/load" {
                    SpawnAsk::Load { acp_id: id, session: session.clone() }
                } else {
                    SpawnAsk::Resume { acp_id: id, session: session.clone() }
                });
                self.cwd = cwd.clone();
                let mut out = Vec::new();
                if self.session.is_some() {
                    self.session = None;
                    out.push(Intent::StopServe);
                }
                out.push(Intent::Spawn { resume: Some(session), cwd });
                out
            }
            "session/prompt" => self.on_prompt(id, params),
            "session/set_mode" => {
                let mode = params["modeId"].as_str().unwrap_or("");
                if !MODES.iter().any(|(id, _, _)| *id == mode) {
                    return vec![Intent::ToClient(error(
                        &id,
                        INVALID_PARAMS,
                        format!("unknown mode {mode:?}"),
                    ))];
                }
                let perm = match mode {
                    "auto" => "auto",
                    "readonly" => "readonly",
                    "plan" | _ => "confirm",
                };
                vec![
                    Intent::Serve { name: "set_plan", extra: vec![("on", json!(mode == "plan"))] },
                    Intent::Serve { name: "set_mode", extra: vec![("mode", json!(perm))] },
                    Intent::ToClient(result(&id, json!({}))),
                    Intent::ToClient(self.mode_update(mode)),
                ]
            }
            "session/list" => {
                let dir = tango_core::paths::sessions_dir();
                let sessions: Vec<Value> = tango_core::session::SessionStore::list(&dir, false)
                    .into_iter()
                    .filter(|s| s["parent"].is_null())
                    .map(|s| {
                        let id = s["id"].as_str().unwrap_or("").to_string();
                        let title = s["name"]
                            .as_str()
                            .filter(|n| !n.is_empty())
                            .or_else(|| s["topic"].as_str().filter(|t| !t.is_empty()))
                            .unwrap_or(&id)
                            .to_string();
                        let mut info = json!({"sessionId": id, "cwd": s["cwd"], "title": title});
                        if let Some(at) = s["updatedAt"].as_str().or(s["createdAt"].as_str()) {
                            info["updatedAt"] = json!(at);
                        }
                        info
                    })
                    .collect();
                vec![Intent::ToClient(result(&id, json!({"sessions": sessions})))]
            }
            other => vec![Intent::ToClient(error(
                &id,
                METHOD_NOT_FOUND,
                format!("method not found: {other}"),
            ))],
        }
    }

    fn on_prompt(&mut self, id: Value, params: Value) -> Vec<Intent> {
        let mut sink = self.images.take();
        let p = Prompt::read(params["prompt"].clone(), |data, mime| {
            sink.as_mut().and_then(|f| f(data, mime))
        });
        self.images = sink;
        if p.text.trim().is_empty() && p.images.is_empty() {
            // `p.dropped` says what was left out; a client that sent only those is told why
            return vec![Intent::ToClient(error(
                &id,
                INVALID_PARAMS,
                if p.dropped.is_empty() {
                    "empty prompt".to_string()
                } else {
                    format!("empty prompt: {} not supported", p.dropped.join(", "))
                },
            ))];
        }
        // the one slash command the adapter advertises is the adapter's to run
        if let Some(cmd) = p.text.trim().strip_prefix('/') {
            if cmd.split_whitespace().next() == Some("compact") {
                return vec![Intent::Compact { acp_id: id }];
            }
        }
        self.next_msg = 0;
        self.turn = Some(Turn::default());
        vec![Intent::Prompt { acp_id: id, text: p.text, images: p.images }]
    }

    /// The client's answer to one of our requests (a permission ask).
    fn on_response(&mut self, id: Value, outcome: Result<Value, (i64, String)>) -> Vec<Intent> {
        // only an answer to an id this adapter made is ours; a client's stray answer is not an
        // error to report
        let Some(our) = id.as_str().filter(|s| self.perms.contains_key(*s)).map(String::from) else {
            return Vec::new();
        };
        let serve_req = self.perms.remove(&our).unwrap_or(0);
        self.perms_by_serve.remove(&serve_req);
        let allow = match outcome {
            Ok(v) => v["outcome"]["optionId"].as_str() == Some("allow"),
            Err(_) => false,
        };
        vec![Intent::Serve {
            name: "permission",
            extra: vec![("request", json!(serve_req)), ("allow", json!(allow))],
        }]
    }

    fn on_notification(&mut self, method: &str, _params: Value) -> Vec<Intent> {
        match method {
            "session/cancel" => {
                let mut out = Vec::new();
                if let Some(t) = self.turn.as_mut() {
                    t.cancelled = true;
                }
                out.push(Intent::Serve { name: "interrupt", extra: vec![] });
                // the protocol requires a pending permission ask to be answered `cancelled`
                let asks: Vec<(String, u64)> = self.perms.drain().collect();
                for (our, serve_req) in asks {
                    out.push(Intent::ToClient(result(&json!(our), json!({"outcome": "cancelled"}))));
                    out.push(Intent::Serve {
                        name: "permission",
                        extra: vec![("request", json!(serve_req)), ("allow", json!(false))],
                    });
                }
                out
            }
            _ => Vec::new(),
        }
    }

    /// The child could not be started: the request that asked for it is refused, not left hanging.
    pub fn spawn_failed(&mut self, why: &str) -> Vec<Intent> {
        self.spawn.take().map_or_else(Vec::new, |ask| {
            let id = match ask {
                SpawnAsk::New { acp_id } | SpawnAsk::Load { acp_id, .. } | SpawnAsk::Resume { acp_id, .. } => acp_id,
            };
            vec![Intent::ToClient(error(&id, INTERNAL_ERROR, format!("tango serve did not start: {why}")))]
        })
    }

    /// The serve child said hello: answer the request that started it.
    pub fn on_hello(&mut self, hello: &Hello) -> Vec<Intent> {
        self.session = hello.session_id.clone();
        self.mode = hello.mode.clone();
        let Some(ask) = self.spawn.take() else {
            return Vec::new();
        };
        let modes = self.mode_state(hello.mode.as_deref());
        let mut out = vec![
            Intent::ToClient(notification(
                "session/update",
                json!({"sessionId": self.session, "update": {"sessionUpdate": "available_commands_update", "availableCommands": COMMANDS.iter().map(|(name, description)| json!({"name": name, "description": description})).collect::<Vec<_>>()}}),
            )),
        ];
        match ask {
            SpawnAsk::New { acp_id } => {
                out.push(Intent::ToClient(result(
                    &acp_id,
                    json!({"sessionId": self.session, "modes": modes}),
                )));
            }
            SpawnAsk::Resume { acp_id, .. } => {
                out.push(Intent::ToClient(result(&acp_id, json!({"modes": modes}))));
            }
            SpawnAsk::Load { acp_id, .. } => {
                // the client's transcript comes from the replay, and the answer follows it
                self.loading = Some(acp_id);
                out.push(Intent::History);
            }
        }
        out
    }

    /// A serve frame.
    pub fn on_frame(&mut self, frame: &Frame) -> Vec<Intent> {
        match frame {
            Frame::Hello(h) => self.on_hello(h),
            Frame::Stream(s) => match s.event.kind.as_deref() {
                Some("text") => {
                    let d = s.event.delta.clone().unwrap_or_default();
                    self.chunk(true, &d)
                }
                Some("thinking") => {
                    let d = s.event.delta.clone().unwrap_or_default();
                    self.chunk(false, &d)
                }
                Some("tool_call_start") => {
                    let id = s.event.id.clone().unwrap_or_default();
                    let name = s.event.name.clone().unwrap_or_else(|| "?".into());
                    self.calls.insert(id.clone(), Call::default());
                    vec![self.tool_call(&id, &name, None, "in_progress", None)]
                }
                Some("tool_call_delta") => {
                    let id = s.event.id.clone().unwrap_or_default();
                    let piece = s.event.delta.clone().unwrap_or_default();
                    let Some(call) = self.calls.get_mut(&id) else {
                        return Vec::new();
                    };
                    call.args.push_str(&piece);
                    let args = call.args.clone();
                    let Ok(input) = serde_json::from_str::<Value>(&args) else {
                        return Vec::new();
                    };
                    if !input.is_object() {
                        return Vec::new();
                    }
                    let summary = tango_core::tool_brief::call_summary(&input).text;
                    vec![self.tool_call_update(&id, &summary, None, Some(&input))]
                }
                // a transient error mid-stream on the tknet/ruaara hubs (transport.rs): that
                // partial is thrown away and the request goes out again. Dropping the message ids
                // makes the retry a NEW message instead of the tail of the discarded one. ACP has
                // no way to retract a chunk already sent, so the half an answer may still be
                // sitting in the client's transcript — a known limitation of this face.
                Some("reset") => {
                    if let Some(turn) = self.turn.as_mut() {
                        turn.message.clear();
                        turn.thought.clear();
                    }
                    // calls the discarded attempt had in flight are void too: a late delta for
                    // one of their ids is ignored instead of resurrecting a ghost tool card
                    self.calls.clear();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            Frame::ToolResult(tr) => self.on_tool_result(tr),
            Frame::PermissionRequest(pr) => {
                let call_id = pr.call.id.clone().unwrap_or_default();
                let title = tango_core::tool_brief::call_summary(&pr.call.input).text;
                let kind = tool_kind(pr.call.name.as_deref().unwrap_or(""));
                let locations = locations(&pr.call.input);
                let input = pr.call.input.clone();
                let our = self.request_id();
                let serve_req = pr.request.unwrap_or(0);
                self.perms.insert(our.clone(), serve_req);
                self.perms_by_serve.insert(serve_req, our.clone());
                let options = vec![
                    json!({"optionId": "allow", "name": "Allow once", "kind": "allow_once"}),
                    json!({"optionId": "reject", "name": "Reject", "kind": "reject_once"}),
                ];
                let mut params = json!({
                    "sessionId": self.session,
                    "toolCall": {
                        "toolCallId": call_id,
                        "title": title,
                        "kind": kind,
                        "status": "pending",
                        "rawInput": input,
                        "locations": locations,
                    },
                    "options": options,
                    "_meta": {"tango": {"reason": pr.reason, "brief": pr.brief, "rules": pr.rules}},
                });
                if let Some(tc) = params["toolCall"].as_object_mut() {
                    if tc["locations"].as_array().is_some_and(|a| a.is_empty()) {
                        tc.remove("locations");
                    }
                }
                vec![Intent::ToClient(request(&our, "session/request_permission", params))]
            }
            Frame::Notice(n) => {
                let text = n.text.clone().unwrap_or_default();
                if self.notices {
                    vec![Intent::ToClient(notification(
                        "session/update",
                        json!({"sessionId": self.session, "update": {"sessionUpdate": "notice", "severity": "info", "title": text}}),
                    ))]
                } else {
                    self.extension("notice", json!({"text": text}))
                }
            }
            Frame::TurnEnd(te) => {
                // not the turn's end: the model may make several rounds (tool calls) inside one
                // ACP turn, and each round ends with a turn_end
                let mut cost = None;
                if let Some(c) = te.total_cost_usd {
                    cost = Some(json!({"amount": c, "currency": "USD"}));
                }
                vec![Intent::ToClient(notification(
                    "session/update",
                    json!({"sessionId": self.session, "update": {
                        "sessionUpdate": "usage_update",
                        "used": te.context_tokens.or(te.usage_input).unwrap_or(0),
                        "size": te.context_window.unwrap_or(0),
                        "cost": cost,
                    }}),
                ))]
            }
            // a command's answer is routed by the shell, which holds the pending map
            Frame::Result(_) => Vec::new(),
            Frame::Error(e) => {
                let msg = e.message.clone().unwrap_or_else(|| "error".into());
                self.extension("error", json!({"message": msg, "fatal": e.fatal}))
            }
            Frame::Retry(r) => self.extension(
                "retry",
                json!({"attempt": r.attempt, "max": r.max, "reason": r.reason}),
            ),
            Frame::Predict(p) => self.extension("predict", json!({"options": p.options})),
            Frame::Diagnostics(d) => self.extension(
                "diagnostics",
                json!({"file": d.file, "problems": d.problems}),
            ),
            Frame::TaskProgress(t) => self.extension(
                "task_progress",
                json!({"callId": t.call_id, "agent": t.agent, "step": t.step, "tool": t.tool, "detail": t.detail}),
            ),
            Frame::CwdMissing(c) => self.extension("cwd_missing", json!({"cwd": c.cwd, "dirs": c.dirs})),
            Frame::TrustRequest(t) => self.extension("trust_request", json!({"root": t.root})),
            Frame::Steered(s) => self.extension("steered", json!({"display": s.display, "text": s.text})),
            // a Background Center transition passes through as an extension, whole
            Frame::Background(b) => self.extension(
                "background",
                json!({"event": b.event, "item": b.item, "pendingReconcile": b.pending_reconcile}),
            ),
            // a side question's deltas belong to a `btw` ask the adapter never sends; a secret
            // prompt needs the TUI, and the tool reports that itself when no client answers
            Frame::Message | Frame::BtwStream(_) | Frame::SecretRequest(_) | Frame::Unknown { .. } => Vec::new(),
        }
    }

    fn on_tool_result(&mut self, tr: &ToolResult) -> Vec<Intent> {
        let id = tr.call.id.clone().unwrap_or_default();
        self.calls.remove(&id);
        let name = tr.call.name.as_deref().unwrap_or("");
        let title = tango_core::tool_brief::call_summary(&tr.call.input).text;
        let status = if tr.is_error { "failed" } else { "completed" };
        let content = match tr.output.as_deref() {
            Some(out) if !out.is_empty() => {
                vec![json!({"type": "content", "content": {"type": "text", "text": out}})]
            }
            _ => Vec::new(),
        };
        let mut fields = json!({
            "title": title,
            "kind": tool_kind(name),
            "status": status,
            "rawInput": tr.call.input,
            "rawOutput": tr.output,
        });
        if let Some(tc) = fields.as_object_mut() {
            if content.is_empty() {
                tc.remove("content");
            } else {
                tc.insert("content".into(), json!(content));
            }
            let locations = locations(&tr.call.input);
            if !locations.is_empty() {
                tc.insert("locations".into(), json!(locations));
            }
        }
        vec![Intent::ToClient(notification(
            "session/update",
            json!({"sessionId": self.session, "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "fields": fields,
            }}),
        ))]
    }

    /// A command's answer, tagged with the kind the shell recorded when it sent it.
    pub fn on_result(&mut self, pending: Pending, id: u64, ok: bool, data: Value, err: Option<String>) -> Vec<Intent> {
        match pending {
            Pending::Ignored => Vec::new(),
            Pending::Compact { acp_id } => {
                if !ok {
                    return vec![Intent::ToClient(error(&acp_id, INTERNAL_ERROR, err.unwrap_or_else(|| "compact failed".into())))];
                }
                vec![
                    Intent::ToClient(notification(
                        "session/update",
                        json!({"sessionId": self.session, "update": {
                            "sessionUpdate": "usage_update",
                            "used": data["contextTokens"].as_u64().unwrap_or(0),
                            "size": data["contextWindow"].as_u64().unwrap_or(0),
                        }}),
                    )),
                    Intent::ToClient(result(&acp_id, json!({"stopReason": "end_turn"}))),
                ]
            }
            Pending::Prompt { acp_id } => {
                let cancelled = self.turn.as_ref().is_some_and(|t| t.cancelled);
                self.turn = None;
                if cancelled {
                    return vec![Intent::ToClient(result(&acp_id, json!({"stopReason": "cancelled"})))];
                }
                if !ok {
                    let msg = err.unwrap_or_else(|| "the turn failed".into());
                    if data["blocked"] == json!(true) {
                        // a content-policy refusal: the client keeps the turn, the text goes
                        return vec![Intent::ToClient(result(&acp_id, json!({"stopReason": "refusal"})))];
                    }
                    if is_max_turns(&msg) {
                        return vec![Intent::ToClient(result(&acp_id, json!({"stopReason": "max_turn_requests"})))];
                    }
                    return vec![Intent::ToClient(error(&acp_id, INTERNAL_ERROR, msg))];
                }
                let stop = data["stopReason"].as_str().unwrap_or("stop");
                let reason = match stop {
                    "aborted" => "cancelled",
                    "content_filter" => "refusal",
                    "length" | "max_tokens" => "max_tokens",
                    _ => "end_turn",
                };
                let mut out = vec![Intent::ToClient(result(&acp_id, json!({"stopReason": reason})))];
                if reason == "refusal" {
                    out.insert(
                        0,
                        self.extension("refusal", json!({"text": data["text"]})).remove(0),
                    );
                }
                out
            }
            Pending::History => {
                // unreachable: the shell answers a history with `on_history`
                let _ = (id, ok, data, err);
                Vec::new()
            }
        }
    }

    /// The `history` answer for a load: the session's past as session updates, then the load's
    /// answer — a client shows the transcript before it can prompt again.
    pub fn on_history(&mut self, reply: &Value) -> Vec<Intent> {
        let mut out = Vec::new();
        // serve answers `history` with the entries in `items` (the latest 300 by default)
        let items = reply["items"].as_array().cloned().unwrap_or_default();
        for (i, it) in items.iter().enumerate() {
            let n = i + 1;
            match it["kind"].as_str().unwrap_or("") {
                kind @ ("user" | "assistant") => {
                    let text = it["display"]
                        .as_str()
                        .filter(|d| !d.is_empty())
                        .or(it["text"].as_str())
                        .unwrap_or("");
                    if text.is_empty() {
                        continue;
                    }
                    let update = if kind == "user" {
                        json!({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": text}, "messageId": format!("u{n}")})
                    } else {
                        json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}, "messageId": format!("m{n}")})
                    };
                    out.push(Intent::ToClient(notification(
                        "session/update",
                        json!({"sessionId": self.session, "update": update}),
                    )));
                }
                "tool" => {
                    let id = format!("h{n}");
                    let name = it["name"].as_str().unwrap_or("?");
                    let input = it["input"].clone();
                    let title = tango_core::tool_brief::call_summary(&input).text;
                    let status = if it["isError"] == json!(true) { "failed" } else { "completed" };
                    let output = it["output"].as_str().unwrap_or("");
                    let mut call = json!({
                        "toolCallId": id,
                        "title": title,
                        "kind": tool_kind(name),
                        "status": "pending",
                        "rawInput": input,
                    });
                    if let Some(o) = call.as_object_mut() {
                        let loc = locations(&input);
                        if !loc.is_empty() {
                            o.insert("locations".into(), json!(loc));
                        }
                    }
                    out.push(Intent::ToClient(notification(
                        "session/update",
                        json!({"sessionId": self.session, "update": {"sessionUpdate": "tool_call", "toolCallId": id, "title": call["title"], "kind": call["kind"], "status": call["status"], "rawInput": call["rawInput"]}}),
                    )));
                    let mut fields = json!({"status": status, "rawOutput": output});
                    if !output.is_empty() {
                        fields["content"] = json!([{"type": "content", "content": {"type": "text", "text": output}}]);
                    }
                    out.push(Intent::ToClient(notification(
                        "session/update",
                        json!({"sessionId": self.session, "update": {"sessionUpdate": "tool_call_update", "toolCallId": id, "fields": fields}}),
                    )));
                }
                _ => {}
            }
        }
        if let Some(acp_id) = self.loading.take() {
            let modes = self.mode_state(self.mode.as_deref());
            out.push(Intent::ToClient(result(&acp_id, json!({"modes": modes}))));
        }
        out
    }

    // ---- the pieces ----

    fn chunk(&mut self, assistant: bool, delta: &str) -> Vec<Intent> {
        if delta.is_empty() {
            return Vec::new();
        }
        let Some(turn) = self.turn.as_mut() else {
            return Vec::new();
        };
        if assistant && turn.message.is_empty() {
            self.next_msg += 1;
            turn.message = format!("m{}", self.next_msg);
        }
        if !assistant && turn.thought.is_empty() {
            self.next_msg += 1;
            turn.thought = format!("t{}", self.next_msg);
        }
        let (kind, id) = if assistant {
            ("agent_message_chunk", turn.message.clone())
        } else {
            ("agent_thought_chunk", turn.thought.clone())
        };
        let session = self.session.clone();
        vec![Intent::ToClient(notification(
            "session/update",
            json!({"sessionId": session, "update": {
                "sessionUpdate": kind,
                "content": {"type": "text", "text": delta},
                "messageId": id,
            }}),
        ))]
    }

    fn tool_call(&mut self, id: &str, name: &str, title: Option<&str>, status: &str, input: Option<&Value>) -> Intent {
        let title = title.map(String::from).unwrap_or_else(|| name.to_string());
        let mut update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": id,
            "title": title,
            "kind": tool_kind(name),
            "status": status,
        });
        if let Some(input) = input {
            update["rawInput"] = input.clone();
            let loc = locations(input);
            if !loc.is_empty() {
                update["locations"] = json!(loc);
            }
        }
        Intent::ToClient(notification(
            "session/update",
            json!({"sessionId": self.session, "update": update}),
        ))
    }

    /// A tool call's title moved on (the arguments parse now): `tool_call_update` with the new
    /// title and the raw input, leaving kind and status alone.
    fn tool_call_update(&mut self, id: &str, title: &str, status: Option<&str>, input: Option<&Value>) -> Intent {
        let mut fields = json!({"title": title});
        if let Some(status) = status {
            fields["status"] = json!(status);
        }
        if let Some(input) = input {
            fields["rawInput"] = input.clone();
            let loc = locations(input);
            if !loc.is_empty() {
                fields["locations"] = json!(loc);
            }
        }
        Intent::ToClient(notification(
            "session/update",
            json!({"sessionId": self.session, "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "fields": fields,
            }}),
        ))
    }

    fn request_id(&mut self) -> String {
        self.next_req += 1;
        format!("tango-{}", self.next_req)
    }

    fn mode_state(&self, current: Option<&str>) -> Value {
        let current = match current {
            Some("auto") => "auto",
            Some("readonly") => "readonly",
            _ => "default",
        };
        json!({
            "currentModeId": current,
            "availableModes": MODES.iter().map(|(id, name, desc)| json!({"id": id, "name": name, "description": desc})).collect::<Vec<_>>(),
        })
    }

    fn mode_update(&self, mode: &str) -> String {
        notification(
            "session/update",
            json!({"sessionId": self.session, "update": {"sessionUpdate": "current_mode_update", "currentModeId": mode}}),
        )
    }

    /// The `_tango/event` extension: a serve frame the ACP protocol has no home for, as one
    /// custom notification (ACP lets a method start with `_`). A client that does not know it
    /// ignores it and loses nothing it was already showing.
    fn extension(&self, kind: &str, frame: Value) -> Vec<Intent> {
        vec![Intent::ToClient(notification(
            "_tango/event",
            json!({"sessionId": self.session, "event": kind, "frame": frame}),
        ))]
    }

}

/// A turn that hit tango's own tool-round fuse: the protocol has a stop reason for it.
fn is_max_turns(msg: &str) -> bool {
    msg.contains("工具循环已达上限") || msg.to_lowercase().contains("max tool rounds") || msg.to_lowercase().contains("maxturns")
}

/// The ACP kind of a tango tool, from its name.
pub fn tool_kind(name: &str) -> &'static str {
    match name {
        "read" => "read",
        "write" | "edit" | "notebook" | "apply_patch" => "edit",
        "bash" => "execute",
        "grep" | "find" | "websearch" | "web_search" => "search",
        "webfetch" | "web_fetch" => "fetch",
        "lsp" => "read",
        _ => "other",
    }
}

/// The file locations a tool call touches, when its arguments name an absolute path.
fn locations(input: &Value) -> Vec<Value> {
    let path = ["path", "file_path"]
        .iter()
        .find_map(|k| input[*k].as_str())
        .filter(|p| p.starts_with('/'));
    match path {
        Some(p) => {
            let mut loc = json!({"path": p});
            if let Some(line) = input["line"].as_u64() {
                loc["line"] = json!(line);
            }
            vec![loc]
        }
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn client(adapter: &mut Adapter, v: Value) -> Vec<Intent> {
        adapter.on_client(&v.to_string())
    }

    /// The one `ToClient` line, parsed: a test asks what it says, not how it is spaced.
    fn one(intents: Vec<Intent>) -> Value {
        let lines: Vec<String> = intents
            .into_iter()
            .filter_map(|i| match i {
                Intent::ToClient(l) => Some(l),
                _ => None,
            })
            .collect();
        assert_eq!(lines.len(), 1, "expected one client line, got {lines:?}");
        serde_json::from_str(&lines[0]).unwrap()
    }

    fn lines(intents: &[Intent]) -> Vec<Value> {
        intents
            .iter()
            .filter_map(|i| match i {
                Intent::ToClient(l) => Some(serde_json::from_str(l).unwrap()),
                _ => None,
            })
            .collect()
    }

    fn hello(session: &str) -> Frame {
        Frame::from_json(json!({
            "type": "hello", "sessionId": session, "model": "m", "mode": "confirm",
            "cwd": "/w", "effort": "off", "efforts": [], "protocol": 1,
        }))
    }

    #[test]
    fn initialize_answers_v1_and_the_capabilities_the_adapter_keeps() {
        let mut a = Adapter::new();
        let out = client(&mut a, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}}}));
        let line = &lines(&out)[0];
        assert_eq!(line["id"], 1);
        let caps = &line["result"]["agentCapabilities"];
        assert_eq!(line["result"]["protocolVersion"], 1);
        assert_eq!(caps["loadSession"], true);
        assert_eq!(caps["promptCapabilities"]["image"], true);
        assert!(caps["sessionCapabilities"]["resume"].is_object(), "session/resume is answered");
        assert!(caps["sessionCapabilities"]["list"].is_object(), "session/list is answered");
        assert_eq!(line["result"]["agentInfo"]["name"], "tango");
        // fs and terminal are the client's capabilities: the adapter never asks for them
        assert_eq!(line["result"]["agentInfo"]["version"], VERSION);
    }

    #[test]
    fn a_new_session_spawns_serve_and_answers_with_the_id_hello_reported() {
        let mut a = Adapter::new();
        let out = client(&mut a, json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": "/w", "mcpServers": []}}));
        assert_eq!(
            out,
            vec![Intent::Spawn { resume: None, cwd: Some("/w".into()) }],
            "nothing is answered until serve says which session it opened"
        );
        let out = a.on_frame(&hello("s1"));
        let l = lines(&out);
        assert_eq!(l[0]["params"]["update"]["sessionUpdate"], "available_commands_update");
        assert_eq!(l[0]["params"]["update"]["availableCommands"][0]["name"], "compact");
        assert_eq!(l[1]["id"], 2);
        assert_eq!(l[1]["result"]["sessionId"], "s1");
        assert_eq!(l[1]["result"]["modes"]["currentModeId"], "default");
        let ids: Vec<&str> = l[1]["result"]["modes"]["availableModes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["default", "auto", "readonly", "plan"]);

        // a second session/new replaces the child: one session per connection
        let out = client(&mut a, json!({"jsonrpc": "2.0", "id": 3, "method": "session/new", "params": {"cwd": "/w2"}}));
        assert_eq!(out, vec![Intent::StopServe, Intent::Spawn { resume: None, cwd: Some("/w2".into()) }]);
    }

    #[test]
    fn session_new_without_an_absolute_cwd_is_refused_before_anything_starts() {
        let mut a = Adapter::new();
        let line = one(client(&mut a, json!({"jsonrpc": "2.0", "id": 4, "method": "session/new", "params": {"cwd": "relative/dir"}})));
        assert_eq!(line["error"]["code"], INVALID_PARAMS);
        assert!(line["error"]["message"].as_str().unwrap().contains("absolute"));
    }

    fn started() -> Adapter {
        let mut a = Adapter::new();
        client(&mut a, json!({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": "/w"}}));
        a.on_frame(&hello("s1"));
        a
    }

    #[test]
    fn a_prompt_becomes_the_serve_command_and_text_deltas_become_one_message() {
        let mut a = started();
        let out = client(&mut a, json!({"jsonrpc": "2.0", "id": 10, "method": "session/prompt", "params": {"sessionId": "s1", "prompt": [{"type": "text", "text": "run the tests"}]}}));
        assert_eq!(out, vec![Intent::Prompt { acp_id: json!(10), text: "run the tests".into(), images: vec![] }]);

        let chunks: Vec<Intent> = [
            json!({"type": "stream", "event": {"type": "text", "delta": "Hel"}}),
            json!({"type": "stream", "event": {"type": "text", "delta": "lo"}}),
        ]
        .iter()
        .flat_map(|f| a.on_frame(&Frame::from_json(f.clone())))
        .collect();
        let l = lines(&chunks);
        assert_eq!(l[0]["params"]["update"]["sessionUpdate"], "agent_message_chunk");
        assert_eq!(l[0]["params"]["update"]["content"]["text"], "Hel");
        assert_eq!(l[1]["params"]["update"]["messageId"], l[0]["params"]["update"]["messageId"], "one message per turn");
        assert_eq!(l[0]["params"]["sessionId"], "s1");

        // thinking is a thought chunk with its own id
        let _ = a.on_frame(&Frame::from_json(json!({"type": "stream", "event": {"type": "thinking", "delta": "hm"}})));
        let l = lines(&a.on_frame(&Frame::from_json(json!({"type": "stream", "event": {"type": "thinking", "delta": "mm"}}))));
        assert_eq!(l[0]["params"]["update"]["sessionUpdate"], "agent_thought_chunk");
        assert_ne!(l[0]["params"]["update"]["messageId"], "m1");

        let l = lines(&a.on_result(Pending::Prompt { acp_id: json!(10) }, 1, true, json!({"stopReason": "stop"}), None));
        assert_eq!(l[0]["id"], 10);
        assert_eq!(l[0]["result"]["stopReason"], "end_turn");
    }

    /// The hubs answer a transient failure after the first token; the transport discards that
    /// partial and asks again. ACP cannot retract a chunk, but the retry must not be appended to
    /// the half an answer the client is already showing.
    #[test]
    fn a_reset_makes_the_retry_a_new_message() {
        let mut a = started();
        client(&mut a, json!({"jsonrpc": "2.0", "id": 10, "method": "session/prompt", "params": {"prompt": [{"type": "text", "text": "x"}]}}));
        let before = lines(&a.on_frame(&Frame::from_json(json!({"type": "stream", "event": {"type": "text", "delta": "half"}}))));
        let first = before[0]["params"]["update"]["messageId"].as_str().unwrap_or("").to_string();
        assert_eq!(first, "m1");
        // nothing goes out for the reset itself: there is no retract in this protocol
        let quiet = a.on_frame(&Frame::from_json(json!({"type": "stream", "event": {"type": "reset", "reason": "api_error: unavailable"}})));
        assert!(quiet.is_empty(), "{quiet:?}");
        let after = lines(&a.on_frame(&Frame::from_json(json!({"type": "stream", "event": {"type": "text", "delta": "fresh"}}))));
        let second = after[0]["params"]["update"]["messageId"].as_str().unwrap_or("").to_string();
        assert_eq!(second, "m2", "the retry starts its own message");
    }

    /// The in-flight tool calls of the discarded attempt are gone too: a `tool_call_delta`
    /// that arrives for the old id must not resurrect it or emit an update.
    #[test]
    fn a_reset_clears_the_in_flight_tool_calls() {
        let mut a = started();
        client(&mut a, json!({"jsonrpc": "2.0", "id": 10, "method": "session/prompt", "params": {"prompt": [{"type": "text", "text": "x"}]}}));
        let l = lines(&a.on_frame(&Frame::from_json(json!({"type": "stream", "event": {"type": "tool_call_start", "id": "c1", "name": "bash"}}))));
        assert_eq!(l[0]["params"]["update"]["sessionUpdate"], "tool_call");
        assert!(a.calls.contains_key("c1"));
        let quiet = a.on_frame(&Frame::from_json(json!({"type": "stream", "event": {"type": "reset", "reason": "api_error: unavailable"}})));
        assert!(quiet.is_empty(), "{quiet:?}");
        assert!(a.calls.is_empty(), "the discarded attempt's calls are cleared");
        let late = a.on_frame(&Frame::from_json(json!({"type": "stream", "event": {"type": "tool_call_delta", "id": "c1", "delta": "{\"command\":\"ls\"}"}})));
        assert!(late.is_empty(), "a late delta for the discarded call is ignored: {late:?}");
    }

    #[test]
    fn a_tool_call_starts_follows_its_arguments_and_says_how_it_ended() {
        let mut a = started();
        client(&mut a, json!({"jsonrpc": "2.0", "id": 10, "method": "session/prompt", "params": {"prompt": [{"type": "text", "text": "x"}]}}));
        let l = lines(&a.on_frame(&Frame::from_json(json!({"type": "stream", "event": {"type": "tool_call_start", "id": "c1", "name": "bash"}}))));
        assert_eq!(l[0]["params"]["update"]["sessionUpdate"], "tool_call");
        assert_eq!(l[0]["params"]["update"]["toolCallId"], "c1");
        assert_eq!(l[0]["params"]["update"]["kind"], "execute");
        assert_eq!(l[0]["params"]["update"]["status"], "in_progress");

        // the arguments arrive in pieces: the title moves on once they parse
        let args = r#"{"command":"cargo test"}"#;
        let (a1, a2) = args.split_at(9);
        assert!(a.on_frame(&Frame::from_json(json!({"type": "stream", "event": {"type": "tool_call_delta", "id": "c1", "delta": a1}}))).is_empty(), "half an argument is no title");
        let l = lines(&a.on_frame(&Frame::from_json(json!({"type": "stream", "event": {"type": "tool_call_delta", "id": "c1", "delta": a2}}))));
        assert_eq!(l[0]["params"]["update"]["sessionUpdate"], "tool_call_update");
        assert_eq!(l[0]["params"]["update"]["fields"]["title"], "cargo test");
        assert_eq!(l[0]["params"]["update"]["fields"]["rawInput"]["command"], "cargo test");

        let l = lines(&a.on_frame(&Frame::from_json(json!({
            "type": "tool_result",
            "call": {"id": "c1", "name": "bash", "input": {"command": "cargo test"}},
            "ms": 12, "isError": false, "output": "ok"
        }))));
        assert_eq!(l[0]["params"]["update"]["fields"]["status"], "completed");
        assert_eq!(l[0]["params"]["update"]["fields"]["content"][0]["content"]["text"], "ok");
        assert_eq!(l[0]["params"]["update"]["fields"]["rawOutput"], "ok");

        let l = lines(&a.on_frame(&Frame::from_json(json!({
            "type": "tool_result", "call": {"id": "c2", "name": "bash", "input": {}}, "isError": true, "output": "boom"
        }))));
        assert_eq!(l[0]["params"]["update"]["fields"]["status"], "failed");
    }

    #[test]
    fn a_permission_ask_goes_out_as_the_protocols_request_and_the_answer_goes_back() {
        let mut a = started();
        let l = lines(&a.on_frame(&Frame::from_json(json!({
            "type": "permission_request", "request": 7,
            "call": {"id": "c1", "name": "bash", "input": {"command": "rm -rf /tmp/x"}},
            "reason": "writes outside the project", "brief": "remove a directory", "rules": ["bash(rm)"]
        }))));
        let req = &l[0];
        assert_eq!(req["method"], "session/request_permission");
        let our = req["id"].as_str().unwrap().to_string();
        assert!(our.starts_with("tango-"), "our ids live in their own namespace: {our}");
        let options = req["params"]["options"].as_array().unwrap();
        assert_eq!(options[0]["optionId"], "allow");
        assert_eq!(options[0]["kind"], "allow_once");
        assert_eq!(options[1]["optionId"], "reject");
        assert_eq!(req["params"]["toolCall"]["toolCallId"], "c1");
        assert_eq!(req["params"]["toolCall"]["status"], "pending");
        assert_eq!(req["params"]["_meta"]["tango"]["reason"], "writes outside the project");

        let out = client(&mut a, json!({"jsonrpc": "2.0", "id": our, "result": {"outcome": {"outcome": "selected", "optionId": "allow"}}}));
        assert_eq!(out, vec![Intent::Serve { name: "permission", extra: vec![("request", json!(7)), ("allow", json!(true))] }]);
        // a second answer to the same ask goes nowhere
        assert!(client(&mut a, json!({"jsonrpc": "2.0", "id": our, "result": {"outcome": {"outcome": "selected", "optionId": "reject"}}})).is_empty());
    }

    #[test]
    fn a_cancel_interrupts_and_the_turn_ends_as_cancelled() {
        let mut a = started();
        client(&mut a, json!({"jsonrpc": "2.0", "id": 10, "method": "session/prompt", "params": {"prompt": [{"type": "text", "text": "x"}]}}));
        let out = client(&mut a, json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": "s1"}}));
        assert_eq!(out, vec![Intent::Serve { name: "interrupt", extra: vec![] }]);
        // serve ends the turn as aborted; the client is told `cancelled`, not an error
        let l = lines(&a.on_result(Pending::Prompt { acp_id: json!(10) }, 1, true, json!({"stopReason": "aborted"}), None));
        assert_eq!(l[0]["result"]["stopReason"], "cancelled");
    }

    #[test]
    fn a_cancel_answers_a_pending_permission_as_cancelled() {
        let mut a = started();
        a.on_frame(&Frame::from_json(json!({
            "type": "permission_request", "request": 7,
            "call": {"id": "c1", "name": "bash", "input": {}}, "reason": "", "brief": "", "rules": []
        })));
        let out = client(&mut a, json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": "s1"}}));
        let l = lines(&out);
        assert_eq!(l[0]["result"]["outcome"], "cancelled");
        assert_eq!(out.last(), Some(&Intent::Serve { name: "permission", extra: vec![("request", json!(7)), ("allow", json!(false))] }));
    }

    #[test]
    fn turn_end_reports_usage_and_the_cost() {
        let mut a = started();
        let l = lines(&a.on_frame(&Frame::from_json(json!({
            "type": "turn_end", "totalCostUsd": 0.5, "contextTokens": 1200, "contextWindow": 200000
        }))));
        let u = &l[0]["params"]["update"];
        assert_eq!(u["sessionUpdate"], "usage_update");
        assert_eq!(u["used"], 1200);
        assert_eq!(u["size"], 200000);
        assert_eq!(u["cost"]["amount"], 0.5);
    }

    #[test]
    fn a_session_that_cannot_start_is_refused_not_left_hanging() {
        let mut a = Adapter::new();
        client(&mut a, json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": "/w"}}));
        let line = one(a.spawn_failed("no such binary"));
        assert_eq!(line["id"], 2);
        assert_eq!(line["error"]["code"], INTERNAL_ERROR);
        assert!(line["error"]["message"].as_str().unwrap().contains("no such binary"));
        // and the failed ask is forgotten: a later hello answers nothing
        assert!(a.on_hello(&match hello("s1") { Frame::Hello(h) => h, _ => unreachable!() }).is_empty());
    }

    #[test]
    fn a_load_replays_history_before_it_answers() {
        let mut a = Adapter::new();
        let out = client(&mut a, json!({"jsonrpc": "2.0", "id": 5, "method": "session/load", "params": {"sessionId": "old", "cwd": "/w", "mcpServers": []}}));
        assert_eq!(out, vec![Intent::Spawn { resume: Some("old".into()), cwd: Some("/w".into()) }]);
        let out = a.on_frame(&hello("old"));
        assert!(lines(&out).iter().all(|l| l["id"].is_null()), "no answer before the replay: {out:?}");
        assert!(out.contains(&Intent::History));

        let out = a.on_history(&json!({"items": [
            {"kind": "user", "text": "look", "display": "look"},
            {"kind": "assistant", "text": "found it"},
            {"kind": "tool", "name": "bash", "input": {"command": "ls"}, "isError": false, "output": "a\nb"}
        ]}));
        let l = lines(&out);
        assert_eq!(l[0]["params"]["update"]["sessionUpdate"], "user_message_chunk");
        assert_eq!(l[0]["params"]["update"]["content"]["text"], "look");
        assert_eq!(l[1]["params"]["update"]["sessionUpdate"], "agent_message_chunk");
        assert_eq!(l[2]["params"]["update"]["sessionUpdate"], "tool_call");
        assert_eq!(l[2]["params"]["update"]["rawInput"]["command"], "ls");
        assert_eq!(l[3]["params"]["update"]["fields"]["status"], "completed");
        assert_eq!(l[4]["id"], 5, "the load is answered last");
        assert_eq!(l[4]["result"]["modes"]["currentModeId"], "default");
    }

    #[test]
    fn modes_map_to_serve_and_the_client_is_told_what_took() {
        let mut a = started();
        let out = client(&mut a, json!({"jsonrpc": "2.0", "id": 6, "method": "session/set_mode", "params": {"sessionId": "s1", "modeId": "plan"}}));
        assert_eq!(
            out[0],
            Intent::Serve { name: "set_plan", extra: vec![("on", json!(true))] }
        );
        assert_eq!(out[1], Intent::Serve { name: "set_mode", extra: vec![("mode", json!("confirm"))] });
        assert_eq!(lines(&out)[0]["result"], json!({}));
        assert_eq!(lines(&out)[1]["params"]["update"]["currentModeId"], "plan");

        let line = one(client(&mut a, json!({"jsonrpc": "2.0", "id": 7, "method": "session/set_mode", "params": {"modeId": "yolo"}})));
        assert_eq!(line["error"]["code"], INVALID_PARAMS);
    }

    #[test]
    fn a_failed_turn_is_an_error_except_for_the_stop_reasons_the_protocol_has() {
        let mut a = started();
        client(&mut a, json!({"jsonrpc": "2.0", "id": 10, "method": "session/prompt", "params": {"prompt": [{"type": "text", "text": "x"}]}}));
        let l = lines(&a.on_result(Pending::Prompt { acp_id: json!(10) }, 1, false, json!({"blocked": true}), Some("refused".into())));
        assert_eq!(l[0]["result"]["stopReason"], "refusal");

        client(&mut a, json!({"jsonrpc": "2.0", "id": 11, "method": "session/prompt", "params": {"prompt": [{"type": "text", "text": "x"}]}}));
        let l = lines(&a.on_result(Pending::Prompt { acp_id: json!(11) }, 2, false, json!({}), Some("单轮工具循环已达上限 64 次（防失控保险丝）".into())));
        assert_eq!(l[0]["result"]["stopReason"], "max_turn_requests");

        client(&mut a, json!({"jsonrpc": "2.0", "id": 12, "method": "session/prompt", "params": {"prompt": [{"type": "text", "text": "x"}]}}));
        let l = lines(&a.on_result(Pending::Prompt { acp_id: json!(12) }, 3, false, json!({}), Some("HTTP 500".into())));
        assert_eq!(l[0]["error"]["code"], INTERNAL_ERROR);
        assert_eq!(l[0]["error"]["message"], "HTTP 500");
    }

    #[test]
    fn compact_is_a_slash_command_the_adapter_runs_itself() {
        let mut a = started();
        let out = client(&mut a, json!({"jsonrpc": "2.0", "id": 8, "method": "session/prompt", "params": {"prompt": [{"type": "text", "text": "/compact"}]}}));
        assert_eq!(out, vec![Intent::Compact { acp_id: json!(8) }]);
        let l = lines(&a.on_result(Pending::Compact { acp_id: json!(8) }, 1, true, json!({"contextTokens": 10, "contextWindow": 100}), None));
        assert_eq!(l[0]["params"]["update"]["used"], 10);
        assert_eq!(l[1]["result"]["stopReason"], "end_turn");
    }

    #[test]
    fn an_unknown_method_is_answered_and_a_stray_response_is_ignored() {
        let mut a = Adapter::new();
        let line = one(client(&mut a, json!({"jsonrpc": "2.0", "id": 9, "method": "fs/read_text_file", "params": {}})));
        assert_eq!(line["error"]["code"], METHOD_NOT_FOUND);
        assert!(client(&mut a, json!({"jsonrpc": "2.0", "id": 99, "result": {}})).is_empty(),
            "an answer to nothing is not an error to report");
    }

    #[test]
    fn frames_the_protocol_has_no_home_for_go_out_as_the_underscore_extension() {
        let mut a = started();
        let l = lines(&a.on_frame(&Frame::from_json(json!({"type": "retry", "attempt": 1, "max": 3, "reason": "HTTP 503"}))));
        assert_eq!(l[0]["method"], "_tango/event", "a custom method starts with _");
        assert_eq!(l[0]["params"]["event"], "retry");
        assert_eq!(l[0]["params"]["frame"]["attempt"], 1);
    }

    #[test]
    fn a_notice_is_a_notice_when_the_client_asked_for_one() {
        let mut a = Adapter::new();
        client(&mut a, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {"session": {"notices": {}}}}}));
        client(&mut a, json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": "/w"}}));
        a.on_frame(&hello("s1"));
        let l = lines(&a.on_frame(&Frame::from_json(json!({"type": "notice", "text": "hi"}))));
        assert_eq!(l[0]["params"]["update"]["sessionUpdate"], "notice");
        assert_eq!(l[0]["params"]["update"]["title"], "hi");

        let mut plain = started();
        let l = lines(&plain.on_frame(&Frame::from_json(json!({"type": "notice", "text": "hi"}))));
        assert_eq!(l[0]["method"], "_tango/event", "no capability, no notice update");
    }

    #[test]
    fn images_become_file_paths_and_a_prompt_that_says_nothing_is_refused() {
        let mut a = Adapter::with_images(Box::new(|data, mime| {
            assert_eq!((data, mime), ("aGk=", "image/png"));
            Some("/tmp/img.png".into())
        }));
        client(&mut a, json!({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": "/w"}}));
        a.on_frame(&hello("s1"));
        let out = client(&mut a, json!({"jsonrpc": "2.0", "id": 2, "method": "session/prompt", "params": {"prompt": [
            {"type": "text", "text": "what is this"},
            {"type": "image", "data": "aGk=", "mimeType": "image/png"}
        ]}}));
        assert_eq!(out, vec![Intent::Prompt { acp_id: json!(2), text: "what is this".into(), images: vec!["/tmp/img.png".into()] }]);

        let line = one(client(&mut a, json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": {"prompt": []}})));
        assert_eq!(line["error"]["code"], INVALID_PARAMS);
    }

    #[test]
    fn tool_kinds_follow_the_tool_names() {
        assert_eq!(tool_kind("read"), "read");
        assert_eq!(tool_kind("write"), "edit");
        assert_eq!(tool_kind("edit"), "edit");
        assert_eq!(tool_kind("bash"), "execute");
        assert_eq!(tool_kind("grep"), "search");
        assert_eq!(tool_kind("webfetch"), "fetch");
        assert_eq!(tool_kind("task"), "other");
        assert_eq!(tool_kind("mcp_figma_get"), "other");
    }

    #[test]
    fn a_location_is_only_a_real_absolute_path() {
        assert_eq!(locations(&json!({"path": "/a/b.rs", "line": 3})), vec![json!({"path": "/a/b.rs", "line": 3})]);
        assert_eq!(locations(&json!({"path": "rel/b.rs"})), Vec::<Value>::new(), "ACP requires absolute paths");
        assert_eq!(locations(&json!({"command": "ls"})), Vec::<Value>::new());
    }
}


// ---------------------------------------------------------------------------------------------
// the IO shell: what `tango acp` and the `tango-acp` binary both run
// ---------------------------------------------------------------------------------------------
use std::io::{BufRead, Write};
use std::sync::mpsc;
use std::time::Duration;
use tango_client::{Child, Line, Spec};

/// What the main loop reads: the client's lines, the serve child's lines (with the epoch of
/// the child that wrote them, so a replaced child's late output is dropped), and its exit.
enum Msg {
    Client(String),
    /// the client's stdin closed: it is gone, so the connection is over
    Eof,
    Serve(u64, Line),
}



/// The adapter's loop over stdio: read the client, drive serve, answer. Returns the exit code.
pub fn serve_stdio() -> i32 {
    let (tx, rx) = mpsc::channel::<Msg>();
    {
        // the client's stdin: one JSON-RPC message per line, until it closes
        let tx = tx.clone();
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                match line {
                    Ok(l) if !l.trim().is_empty() => {
                        if tx.send(Msg::Client(l)).is_err() {
                            return;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            let _ = tx.send(Msg::Eof);
        });
    }

    let mut adapter = Adapter::with_images(Box::new(write_image));
    let mut child: Option<Child> = None;
    let mut epoch = 0u64;
    let mut pending: HashMap<u64, Pending> = HashMap::new();
    let stdout = std::io::stdout();

    loop {
        // the last sender is `tx`; once the reader thread is gone and no child holds a lane,
        // recv fails and the loop ends
        let Ok(msg) = rx.recv() else { break };
        let intents = match msg {
            Msg::Eof => {
                if let Some(mut c) = child.take() {
                    c.shutdown("acp", Duration::from_millis(1500));
                }
                return 0;
            }
            Msg::Client(line) => adapter.on_client(&line),
            Msg::Serve(e, line) => {
                if Some(e) != (child.as_ref().map(|_| epoch)) {
                    Vec::new() // a replaced child's late output
                } else {
                    match line {
                        Line::Out(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                            Ok(v) => {
                                let frame = Frame::from_json(v);
                                match frame {
                                    Frame::Result(r) => {
                                        let kind = pending.remove(&r.id.unwrap_or(0)).unwrap_or(Pending::Ignored);
                                        match kind {
                                            Pending::History => adapter.on_history(&r.data),
                                            kind => adapter.on_result(
                                                kind,
                                                r.id.unwrap_or(0),
                                                r.ok,
                                                r.data,
                                                r.error,
                                            ),
                                        }
                                    }
                                    frame => adapter.on_frame(&frame),
                                }
                            }
                            Err(_) => Vec::new(),
                        },
                        // serve's human log: the editor's output pane, never the protocol
                        Line::Err(l) => {
                            eprintln!("{l}");
                            Vec::new()
                        }
                        Line::Gone => {
                            // the session died: whatever was waiting on it is answered with an
                            // error, never left hanging
                            child = None;
                            let waiting: Vec<Pending> = pending.drain().map(|(_, kind)| kind).collect();
                            let mut out = Vec::new();
                            for kind in waiting {
                                let acp_id = match kind {
                                    Pending::Prompt { acp_id } | Pending::Compact { acp_id } => acp_id,
                                    _ => continue,
                                };
                                out.push(Intent::ToClient(wire::error(
                                    &acp_id,
                                    wire::INTERNAL_ERROR,
                                    "tango serve exited",
                                )));
                            }
                            out
                        }
                    }
                }
            }
        };
        for intent in intents {
            match intent {
                Intent::ToClient(line) => {
                    let mut out = stdout.lock();
                    if writeln!(out, "{line}").and_then(|_| out.flush()).is_err() {
                        // the client hung up: stop the child and leave
                        if let Some(c) = child.as_mut() {
                            c.shutdown("acp", Duration::from_millis(500));
                        }
                        return 0;
                    }
                }
                Intent::Prompt { acp_id, text, images } => {
                    if let Some(c) = child.as_mut() {
                        let id = c.command(
                            "prompt",
                            vec![("text", serde_json::json!(text)), ("images", serde_json::json!(images))],
                        );
                        pending.insert(id, Pending::Prompt { acp_id });
                    }
                }
                Intent::Compact { acp_id } => {
                    if let Some(c) = child.as_mut() {
                        let id = c.command("compact", vec![]);
                        pending.insert(id, Pending::Compact { acp_id });
                    }
                }
                Intent::History => {
                    if let Some(c) = child.as_mut() {
                        let id = c.command("history", vec![]);
                        pending.insert(id, Pending::History);
                    }
                }
                Intent::Serve { name, extra } => {
                    if let Some(c) = child.as_mut() {
                        // no id: serve runs the command and writes no answer, which is what an
                        // intent with nothing to say back wants
                        let mut frame = serde_json::json!({"cmd": name});
                        if let Some(m) = frame.as_object_mut() {
                            for (k, v) in extra {
                                m.insert(k.to_string(), v);
                            }
                        }
                        c.notify(&frame);
                    }
                }
                Intent::Spawn { resume, cwd } => {
                    if let Some(mut c) = child.take() {
                        c.shutdown("switch", Duration::from_millis(1500));
                    }
                    epoch += 1;
                    let (lines, lrx) = mpsc::channel::<Line>();
                    let spec = Spec {
                        bin: None,
                        resume: resume.as_deref(),
                        mode: None,
                        model: None,
                        cwd: cwd.as_deref().map(std::path::Path::new),
                    };
                    match Child::spawn(&spec, lines) {
                        Ok(c) => {
                            child = Some(c);
                            let tx = tx.clone();
                            let e = epoch;
                            std::thread::spawn(move || {
                                while let Ok(l) = lrx.recv() {
                                    if tx.send(Msg::Serve(e, l)).is_err() {
                                        return;
                                    }
                                }
                            });
                        }
                        Err(e) => {
                            eprintln!("tango acp: cannot start tango serve: {e}");
                            // the request that asked for the session is refused, not left hanging
                            for intent in adapter.spawn_failed(&e.to_string()) {
                                if let Intent::ToClient(line) = intent {
                                    let mut out = stdout.lock();
                                    let _ = writeln!(out, "{line}").and_then(|_| out.flush());
                                }
                            }
                        }
                    }
                }
                Intent::StopServe => {
                    if let Some(mut c) = child.take() {
                        c.shutdown("switch", Duration::from_millis(1500));
                    }
                }
            }
        }
    }
    if let Some(mut c) = child.take() {
        c.shutdown("acp", Duration::from_millis(1500));
    }
    0
}

/// Write an image a client sent, so a prompt can carry it like any other attachment.
fn write_image(data: &str, mime: &str) -> Option<String> {
    let bytes = wire::base64_decode(data)?;
    let ext = wire::image_extension(mime);
    let dir = std::env::temp_dir();
    let name = format!(
        "tango-acp-{}-{}.{ext}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let path = dir.join(name);
    std::fs::write(&path, bytes).ok()?;
    Some(path.to_string_lossy().into_owned())
}
