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
use std::collections::{BTreeSet, HashMap};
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
    /// run ONE automatic background-result reconciliation, waiting for its final outcome
    BackgroundReconcile { uids: Vec<String> },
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
    /// an automatic background-result turn: no user JSON-RPC id waits for it
    BackgroundReconcile,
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
    /// automatic background-result turn: buffer its text until `message` so a `…` no-op
    /// can be suppressed instead of leaking a chunk to the editor
    background: bool,
    buffered_text: String,
    buffered_thinking: String,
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
    /// The ACP side of the Background Center handshake: live `continue` completions wait
    /// for a real user prompt in this serve and an idle, permission-free boundary, then run
    /// as ONE batched `background_reconcile` with `waitForOutcome: true`.
    bg_pending: BTreeSet<String>,
    bg_inflight: Vec<String>,
    bg_ride: BTreeSet<String>,
    bg_running: BTreeSet<String>,
    bg_seen_finished: BTreeSet<String>,
    bg_waiting: bool,
    bg_user_prompted: bool,
    bg_wait_prompt: bool,
    bg_retry_at: Option<std::time::Instant>,
    bg_attempts: u8,
    bg_busy_attempts: u8,
    /// a `/compact` request is in flight: keep the automatic handshake idle until it answers
    compact_waiting: bool,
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
                self.reset_background_session();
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
                self.reset_background_session();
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
                self.compact_waiting = true;
                return vec![Intent::Compact { acp_id: id }];
            }
        }
        self.next_msg = 0;
        self.note_user_prompt_sent();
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
        // a fresh serve never inherits an automatic turn or its user-prompt gate
        self.reset_background_session();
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
                        turn.buffered_text.clear();
                        turn.buffered_thinking.clear();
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
                json!({
                    "callId": t.call_id,
                    "taskId": t.task_id,
                    "agent": t.agent,
                    "step": t.step,
                    "tool": t.tool,
                    "detail": t.detail,
                    "model": t.model,
                    "kind": t.kind,
                    "log": t.log,
                    "background": t.background,
                    "sessionId": t.session_id,
                }),
            ),
            Frame::CwdMissing(c) => self.extension("cwd_missing", json!({"cwd": c.cwd, "dirs": c.dirs})),
            Frame::TrustRequest(t) => self.extension("trust_request", json!({"root": t.root})),
            Frame::Steered(s) => self.extension("steered", json!({"display": s.display, "text": s.text})),
            // a Background Center transition passes through as an extension, whole
            Frame::Background(b) => {
                self.observe_background(b);
                self.extension(
                    "background",
                    json!({"event": b.event, "item": b.item, "pendingReconcile": b.pending_reconcile}),
                )
            }
            Frame::Message => self.flush_background_message(),
            // a side question's deltas belong to a `btw` ask the adapter never sends; a secret
            // prompt needs the TUI, and the tool reports that itself when no client answers
            Frame::BtwStream(_) | Frame::SecretRequest(_) | Frame::Unknown { .. } => Vec::new(),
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
                self.compact_waiting = false;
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
                let accepted = !cancelled
                    && ok
                    && data["blocked"] != json!(true)
                    && !matches!(
                        data["stopReason"].as_str(),
                        Some("aborted" | "content_filter" | "error" | "omit_images")
                    );
                self.finish_user_prompt_background(accepted);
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
            Pending::BackgroundReconcile => {
                self.on_background_result(ok, &data, std::time::Instant::now())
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
                    if kind == "user" && it["displayKind"] == json!("background") {
                        // automatic background-result turns are muted harness notices,
                        // not something the person typed
                        out.extend(self.background_notice(&format!("· {text}")));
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

    fn bg_delay(attempt: u8) -> std::time::Duration {
        std::time::Duration::from_secs(match attempt {
            0 | 1 => 2,
            2 => 4,
            3 => 8,
            4 => 16,
            _ => 30,
        })
    }

    fn reset_background_session(&mut self) {
        self.bg_pending.clear();
        self.bg_inflight.clear();
        self.bg_ride.clear();
        self.bg_running.clear();
        self.bg_seen_finished.clear();
        self.bg_waiting = false;
        self.bg_user_prompted = false;
        self.bg_wait_prompt = false;
        self.bg_retry_at = None;
        self.bg_attempts = 0;
        self.bg_busy_attempts = 0;
        self.compact_waiting = false;
        if self.turn.as_ref().is_some_and(|t| t.background) {
            self.turn = None;
        }
    }

    /// The serve child exited: nothing it was doing can start an automatic turn any more.
    pub fn on_serve_gone(&mut self) {
        self.compact_waiting = false;
        self.bg_user_prompted = false;
        self.bg_waiting = false;
        self.bg_inflight.clear();
        self.bg_wait_prompt = false;
        self.bg_retry_at = None;
        if self.turn.as_ref().is_some_and(|t| t.background) {
            self.turn = None;
        }
    }

    fn note_user_prompt_sent(&mut self) {
        self.bg_user_prompted = true;
        self.bg_wait_prompt = false;
        self.bg_retry_at = None;
        self.bg_attempts = 0;
        self.bg_busy_attempts = 0;
        let pending: Vec<String> = self.bg_pending.iter().cloned().collect();
        self.bg_pending.clear();
        for uid in pending {
            self.bg_ride.insert(uid);
        }
    }

    fn finish_user_prompt_background(&mut self, accepted: bool) {
        let ridden: Vec<String> = self.bg_ride.iter().cloned().collect();
        self.bg_ride.clear();
        if accepted || ridden.is_empty() {
            return;
        }
        for uid in ridden {
            self.bg_pending.insert(uid);
        }
        self.bg_busy_attempts = 0;
        self.bg_attempts = self.bg_attempts.saturating_add(1);
        if self.bg_attempts >= 3 {
            self.bg_wait_prompt = true;
            self.bg_retry_at = None;
        } else {
            self.bg_retry_at = Some(std::time::Instant::now() + Self::bg_delay(self.bg_attempts));
        }
    }

    fn observe_background(&mut self, b: &tango_client::frame::Background) {
        let Some(uid) = b.item["uid"].as_str().filter(|u| !u.is_empty()).map(String::from) else {
            return;
        };
        match b.event.as_deref() {
            Some("started") => {
                self.bg_running.insert(uid);
            }
            Some("finished") => {
                self.bg_running.remove(&uid);
                if !self.bg_seen_finished.insert(uid.clone()) {
                    return;
                }
                let status = b.item["status"].as_str().unwrap_or("");
                let policy = b.item["onComplete"].as_str().unwrap_or("");
                if b.pending_reconcile
                    && policy == "continue"
                    && matches!(status, "done" | "failed")
                {
                    self.bg_pending.insert(uid);
                    self.bg_attempts = 0;
                    self.bg_busy_attempts = 0;
                    self.bg_retry_at = None;
                }
            }
            _ => {}
        }
    }

    fn background_reconcile_safe(&self) -> bool {
        self.bg_user_prompted
            && self.session.is_some()
            && self.spawn.is_none()
            && self.loading.is_none()
            && self.turn.is_none()
            && self.perms.is_empty()
            && !self.bg_waiting
            && !self.compact_waiting
    }

    fn background_notice(&self, text: &str) -> Vec<Intent> {
        if self.notices {
            vec![Intent::ToClient(notification(
                "session/update",
                json!({"sessionId": self.session, "update": {
                    "sessionUpdate": "notice", "severity": "info", "title": text,
                }}),
            ))]
        } else {
            self.extension("notice", json!({"text": text}))
        }
    }

    /// Heartbeat: start one batched background reconciliation when this session is safe.
    pub fn tick(&mut self, now: std::time::Instant) -> Vec<Intent> {
        if self.bg_pending.is_empty()
            || self.bg_wait_prompt
            || !self.background_reconcile_safe()
        {
            return Vec::new();
        }
        if self.bg_retry_at.is_some_and(|at| now < at) {
            return Vec::new();
        }
        let uids: Vec<String> = self.bg_pending.iter().cloned().collect();
        self.bg_pending.clear();
        self.bg_inflight = uids.clone();
        self.bg_waiting = true;
        self.next_msg = 0;
        self.turn = Some(Turn { background: true, ..Turn::default() });
        vec![Intent::BackgroundReconcile { uids }]
    }

    fn flush_background_message(&mut self) -> Vec<Intent> {
        let session = self.session.clone();
        let Some(turn) = self.turn.as_mut() else {
            return Vec::new();
        };
        if !turn.background {
            return Vec::new();
        }
        let thinking = std::mem::take(&mut turn.buffered_thinking);
        let text = std::mem::take(&mut turn.buffered_text);
        let mut out = Vec::new();
        if !thinking.trim().is_empty() {
            if turn.thought.is_empty() {
                self.next_msg += 1;
                turn.thought = format!("t{}", self.next_msg);
            }
            out.push(Intent::ToClient(notification(
                "session/update",
                json!({"sessionId": session, "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {"type": "text", "text": thinking},
                    "messageId": turn.thought,
                }}),
            )));
        }
        if !text.trim().is_empty() && text.trim() != "…" {
            if turn.message.is_empty() {
                self.next_msg += 1;
                turn.message = format!("m{}", self.next_msg);
            }
            out.push(Intent::ToClient(notification(
                "session/update",
                json!({"sessionId": session, "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": text},
                    "messageId": turn.message,
                }}),
            )));
        }
        out
    }

    /// The final `waitForOutcome` reply of an automatic background reconcile turn.
    pub fn on_background_result(
        &mut self,
        ok: bool,
        data: &Value,
        now: std::time::Instant,
    ) -> Vec<Intent> {
        if !self.bg_waiting {
            return Vec::new();
        }
        let batch = std::mem::take(&mut self.bg_inflight);
        self.bg_waiting = false;
        let mut out = self.flush_background_message();
        if self.turn.as_ref().is_some_and(|t| t.background) {
            self.turn = None;
        }
        let count = batch.len();
        if ok && data["started"] == json!(false) {
            match data["reason"].as_str().unwrap_or("") {
                "notify-only" => {
                    for uid in &batch {
                        self.bg_pending.remove(uid);
                    }
                    self.bg_attempts = 0;
                    self.bg_busy_attempts = 0;
                    self.bg_retry_at = None;
                    out.extend(self.background_notice("Background results already handled · 后台结果无需处理"));
                }
                "restart" => {
                    for uid in batch {
                        self.bg_pending.insert(uid);
                    }
                    self.bg_wait_prompt = true;
                    self.bg_retry_at = None;
                    out.extend(self.background_notice(&format!(
                        "⏳ {count} background result(s) wait for your next prompt · 下次提问时一并处理"
                    )));
                }
                _ => {
                    for uid in batch {
                        self.bg_pending.insert(uid);
                    }
                    self.bg_busy_attempts = self.bg_busy_attempts.saturating_add(1).min(5);
                    self.bg_retry_at = Some(now + Self::bg_delay(self.bg_busy_attempts));
                    out.extend(self.background_notice(
                        "⏳ Background results pending; will retry · 后台结果稍后自动继续",
                    ));
                }
            }
        } else if ok && data["completed"] == json!(true) {
            for uid in &batch {
                self.bg_pending.remove(uid);
            }
            self.bg_attempts = 0;
            self.bg_busy_attempts = 0;
            self.bg_retry_at = None;
            self.bg_wait_prompt = false;
            let running = self.bg_running.len();
            let text = if running > 0 {
                format!(
                    "✓ Background results handled · 后台结果已处理 · {running} still running"
                )
            } else {
                "✓ Background results handled · 后台结果已处理".to_string()
            };
            out.extend(self.background_notice(&text));
        } else {
            for uid in batch {
                self.bg_pending.insert(uid);
            }
            if data["interrupted"] == json!(true) {
                self.bg_wait_prompt = true;
                self.bg_retry_at = None;
                out.extend(self.background_notice(&format!(
                    "⏸ {count} background result(s) kept for your next prompt · 已暂停，下次提问时一并处理"
                )));
            } else {
                self.bg_attempts = self.bg_attempts.saturating_add(1);
                if self.bg_attempts >= 3 {
                    self.bg_wait_prompt = true;
                    self.bg_retry_at = None;
                    out.extend(self.background_notice(&format!(
                        "! {count} background result(s) not handled yet; kept for the next prompt or completion · 已保留"
                    )));
                } else {
                    self.bg_retry_at = Some(now + Self::bg_delay(self.bg_attempts));
                    out.extend(self.background_notice(
                        "! Background result handling failed; will retry · 稍后自动重试",
                    ));
                }
            }
        }
        out
    }

    fn chunk(&mut self, assistant: bool, delta: &str) -> Vec<Intent> {
        if delta.is_empty() {
            return Vec::new();
        }
        let Some(turn) = self.turn.as_mut() else {
            return Vec::new();
        };
        if turn.background {
            if assistant {
                turn.buffered_text.push_str(delta);
            } else {
                turn.buffered_thinking.push_str(delta);
            }
            return Vec::new();
        }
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
    fn a_task_progress_extension_carries_background_and_log_fields() {
        let mut a = started();
        let l = lines(&a.on_frame(&Frame::from_json(json!({
            "type": "task_progress", "callId": "c1", "taskId": "t1", "agent": "general",
            "step": 2, "tool": "bash", "detail": "cargo test", "model": "m",
            "kind": "step", "log": "cargo test --workspace", "background": true, "sessionId": "sub-9"
        }))));
        assert_eq!(l.len(), 1, "{l:?}");
        assert_eq!(l[0]["method"], "_tango/event");
        assert_eq!(l[0]["params"]["event"], "task_progress");
        let f = &l[0]["params"]["frame"];
        assert_eq!(f["background"], true);
        assert_eq!(f["sessionId"], "sub-9");
        assert_eq!(f["taskId"], "t1");
        assert_eq!(f["kind"], "step");
        assert_eq!(f["model"], "m");
        assert_eq!(f["log"], "cargo test --workspace");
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

    fn bg(event: &str, uid: &str, status: &str, on_complete: &str, pending: bool) -> Frame {
        Frame::from_json(json!({
            "type": "background", "event": event,
            "item": {
                "uid": uid, "id": "p1", "kind": "process", "title": "cargo test", "cwd": "/w",
                "status": status, "startedAt": "2026-12-25T00:00:00Z", "endedAt": "2026-12-25T00:01:00Z",
                "sessionId": null, "unread": false, "onComplete": on_complete
            },
            "pendingReconcile": pending
        }))
    }

    fn user_turn(a: &mut Adapter, acp: u64) {
        let _ = client(a, json!({"jsonrpc": "2.0", "id": acp, "method": "session/prompt", "params": {
            "prompt": [{"type": "text", "text": "run the build"}]
        }}));
        let _ = a.on_result(Pending::Prompt { acp_id: json!(acp) }, acp, true, json!({"stopReason": "stop"}), None);
    }

    fn reconcile_intent(out: &[Intent]) -> Option<Vec<String>> {
        out.iter().find_map(|i| match i {
            Intent::BackgroundReconcile { uids } => Some(uids.clone()),
            _ => None,
        })
    }

    #[test]
    fn a_continue_completion_auto_reconciles_only_at_a_safe_boundary_and_once() {
        let now = std::time::Instant::now();
        let mut a = started();
        // a restart with no prompt in this serve never starts a turn; the first user
        // prompt claims that old receipt and rides it as harness context instead
        let _ = a.on_frame(&bg("finished", "process:old", "done", "continue", true));
        assert!(a.tick(now).is_empty(), "no user prompt yet");
        // a user turn is a busy boundary: wait for its result
        let out = client(&mut a, json!({"jsonrpc": "2.0", "id": 10, "method": "session/prompt", "params": {
            "prompt": [{"type": "text", "text": "start it"}]
        }}));
        assert!(matches!(out.as_slice(), [Intent::Prompt { .. }]));
        let _ = a.on_frame(&bg("started", "process:a", "running", "continue", false));
        let _ = a.on_frame(&bg("finished", "process:a", "done", "continue", true));
        let _ = a.on_frame(&bg("started", "process:b", "running", "continue", false));
        let _ = a.on_frame(&bg("finished", "process:b", "done", "continue", true));
        let _ = a.on_frame(&bg("finished", "process:n", "done", "notify", false));
        assert!(a.tick(now).is_empty(), "the user turn is still running");
        let _ = a.on_result(Pending::Prompt { acp_id: json!(10) }, 1, true, json!({"stopReason": "stop"}), None);
        // a permission dialog holds the boundary until answered
        let ask = lines(&a.on_frame(&Frame::from_json(json!({
            "type": "permission_request", "request": 7,
            "call": {"id": "c1", "name": "bash", "input": {"command": "echo hi"}},
            "reason": "run it"
        }))));
        let our = ask[0]["id"].as_str().unwrap().to_string();
        assert!(a.tick(now).is_empty(), "permission unanswered");
        let _ = client(&mut a, json!({"jsonrpc": "2.0", "id": our, "result": {"outcome": {"optionId": "allow"}}}));
        let out = a.tick(now);
        assert_eq!(reconcile_intent(&out), Some(vec!["process:a".into(), "process:b".into()]), "{out:?}");
        assert!(a.tick(now).is_empty(), "in-flight batch must not be sent twice");
        let notice = lines(&a.on_result(
            Pending::BackgroundReconcile,
            2,
            true,
            json!({"started": true, "batch": ["process:a", "process:b"], "completed": true, "interrupted": false}),
            None,
        ));
        assert!(notice.iter().any(|l| l.to_string().contains("Background results handled")), "{notice:?}");
        assert!(a.tick(now + std::time::Duration::from_secs(10)).is_empty(), "completed once");
    }

    #[test]
    fn an_acp_auto_reconcile_buffers_its_reply_and_hides_ellipsis() {
        let now = std::time::Instant::now();
        let mut a = started();
        user_turn(&mut a, 10);
        let _ = a.on_frame(&bg("finished", "process:a", "done", "continue", true));
        assert_eq!(reconcile_intent(&a.tick(now)).as_deref(), Some(["process:a".to_string()].as_slice()));
        // the model says there is nothing to tell: no agent_message_chunk goes out
        let _ = a.on_frame(&Frame::from_json(json!({"type": "stream", "event": {"type": "text", "delta": "…"}})));
        let outs = a.on_frame(&Frame::Message);
        assert!(outs.is_empty(), "ellipsis-only reply is suppressed: {outs:?}");
        let _ = a.on_background_result(
            true,
            &json!({"started": true, "batch": ["process:a"], "completed": true, "interrupted": false}),
            now,
        );
        // a real follow-up is buffered as one message instead of leaking half a progress line
        let _ = a.on_frame(&bg("finished", "process:b", "done", "continue", true));
        assert_eq!(reconcile_intent(&a.tick(now)).as_deref(), Some(["process:b".to_string()].as_slice()));
        let _ = a.on_frame(&Frame::from_json(json!({"type": "stream", "event": {"type": "text", "delta": "refreshed the build"}})));
        let out = lines(&a.on_frame(&Frame::Message));
        assert!(
            out.iter().any(|l| l["params"]["update"]["content"]["text"] == "refreshed the build"),
            "the follow-up reaches the editor: {out:?}"
        );
        let _ = a.on_background_result(
            true,
            &json!({"started": true, "batch": ["process:b"], "completed": true, "interrupted": false}),
            now,
        );
    }

    #[test]
    fn acp_background_busy_declines_back_off_and_interrupts_wait_for_a_prompt() {
        let now = std::time::Instant::now();
        let mut a = started();
        user_turn(&mut a, 10);
        let _ = a.on_frame(&bg("finished", "process:x", "done", "continue", true));
        assert!(reconcile_intent(&a.tick(now)).is_some());
        let _ = a.on_result(
            Pending::BackgroundReconcile,
            2,
            true,
            json!({"started": false, "reason": "busy"}),
            None,
        );
        assert!(a.tick(now + std::time::Duration::from_millis(100)).is_empty(), "backoff");
        let out = a.tick(now + std::time::Duration::from_secs(3));
        assert_eq!(reconcile_intent(&out).as_deref(), Some(["process:x".to_string()].as_slice()));
        let _ = a.on_result(
            Pending::BackgroundReconcile,
            3,
            true,
            json!({"started": true, "batch": ["process:x"], "completed": false, "interrupted": true}),
            None,
        );
        assert!(a.tick(now + std::time::Duration::from_secs(100)).is_empty(), "a stopped turn waits");
        // the next user prompt rides the kept receipt instead of triggering a second turn
        let _ = client(&mut a, json!({"jsonrpc": "2.0", "id": 11, "method": "session/prompt", "params": {
            "prompt": [{"type": "text", "text": "what happened?"}]
        }}));
        assert!(a.tick(now + std::time::Duration::from_secs(101)).is_empty());
        // that prompt failed: keep the riding receipt for the next offer
        let _ = a.on_result(Pending::Prompt { acp_id: json!(11) }, 4, false, json!({}), Some("HTTP 500".into()));
        assert!(!a.tick(now + std::time::Duration::from_secs(110)).is_empty(), "a failed ride is offered again");
    }

    #[test]
    fn acp_compaction_keeps_the_automatic_background_turn_waiting() {
        let now = std::time::Instant::now();
        let mut a = started();
        user_turn(&mut a, 10);
        let _ = a.on_frame(&bg("finished", "process:z", "done", "continue", true));
        let out = client(&mut a, json!({"jsonrpc": "2.0", "id": 20, "method": "session/prompt", "params": {
            "prompt": [{"type": "text", "text": "/compact"}]
        }}));
        assert!(matches!(out.as_slice(), [Intent::Compact { .. }]));
        assert!(a.tick(now).is_empty(), "/compact is still running");
        let _ = a.on_result(
            Pending::Compact { acp_id: json!(20) },
            5,
            true,
            json!({"contextTokens": 1, "contextWindow": 100}),
            None,
        );
        assert_eq!(
            reconcile_intent(&a.tick(now)).as_deref(),
            Some(["process:z".to_string()].as_slice()),
            "the batch starts once compaction is done"
        );
    }

    #[test]
    fn background_harness_turns_replay_as_notices_not_user_messages() {
        let mut a = started();
        let out = a.on_history(&json!({"items": [
            {"kind": "user", "text": "后台结果处理", "display": "后台结果处理", "displayKind": "background"},
            {"kind": "assistant", "text": "done"}
        ]}));
        let l = lines(&out);
        assert!(
            l.iter().all(|v| v["params"]["update"]["sessionUpdate"] != "user_message_chunk"),
            "the automatic background prompt is not something the user typed: {l:?}"
        );
        assert!(l.iter().any(|v| v.to_string().contains("后台结果处理")), "{l:?}");
        assert_eq!(l.last().unwrap()["params"]["update"]["content"]["text"], "done");
    }

    #[test]
    fn a_new_acp_session_resets_the_automatic_gate() {
        let now = std::time::Instant::now();
        let mut a = started();
        user_turn(&mut a, 10);
        let _ = a.on_frame(&bg("finished", "process:r", "done", "continue", true));
        let _ = a.on_frame(&hello("s2"));
        assert!(a.tick(now).is_empty(), "a fresh hello/session never inherits a pending auto turn");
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
        // recv fails and the loop ends. The timeout is the heartbeat for an idle automatic
        // background reconciliation (retry backoff, draft-free editor).
        let mut intents = match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(msg) => match msg {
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
                                adapter.on_serve_gone();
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
            },
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Vec::new(),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        intents.extend(adapter.tick(std::time::Instant::now()));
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
                Intent::BackgroundReconcile { uids } => {
                    if let Some(c) = child.as_mut() {
                        let id = c.command(
                            "background_reconcile",
                            vec![
                                ("uids", json!(uids)),
                                ("waitForOutcome", json!(true)),
                            ],
                        );
                        pending.insert(id, Pending::BackgroundReconcile);
                    } else {
                        adapter.on_serve_gone();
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
                    adapter.on_serve_gone();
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
