//! The frames `tango serve` writes, as one typed model every face reads.
//!
//! [`Child`](crate::Child) hands each stdout line over as text ([`Line::Out`](crate::Line));
//! [`Frame::from_json`] turns that JSON into the types here, so the TUI, the ACP adapter and a
//! desktop shell agree on what a frame is without each keeping its own string keys.
//!
//! Parsing is lenient, field by field: a missing or wrongly-typed field is `None` and the rest of
//! the frame survives, which is what `as_str()` / `as_u64()` reading a [`Value`] did before. A
//! type this crate does not model stays readable as [`Frame::Unknown`] with its raw JSON.
//!
//! the fields are exactly the ones serve emits (README "Serve protocol"); a frame that grows a
//! field keeps parsing, and a reader that needs it takes it from `Unknown`'s raw JSON until the
//! type here learns about it.

use serde_json::Value;

/// One serve frame, parsed.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    /// the session's opening frame: what serve was started with and what it holds
    Hello(Hello),
    /// token deltas of a running turn
    Stream(Stream),
    /// the turn's assistant text is complete: the client commits what it collected
    Message,
    /// a running `task` sub-agent took a step
    TaskProgress(TaskProgress),
    /// a Background Center item started or finished live (one of each per item; a restart
    /// replays nothing for old history)
    Background(Background),
    /// an undecided project has trust-gated config keys: ask once
    TrustRequest(TrustRequest),
    /// the model call stopped; `text` is the next user message and the turn keeps its work
    Steered(Steered),
    /// the model's guess at the user's next line (after a finished prompt turn)
    Predict(Predict),
    /// a chat-line notice (warnings, goal/subtask status): never part of a stream
    Notice(Notice),
    /// one tool call finished
    ToolResult(ToolResult),
    /// a tool call needs the user's answer
    PermissionRequest(PermissionRequest),
    /// an agent tool asks for a secret value: masked input, answered by `secret_answer`
    SecretRequest(SecretRequest),
    /// the turn ended: usage, context, cost
    TurnEnd(TurnEnd),
    /// a side question's delta, tagged with its request id; never in the session history
    BtwStream(BtwStream),
    /// a command's answer (`id` is the id [`Client::command`](crate::Client::command) returned)
    Result(Reply),
    /// the model call failed before any output and is retried
    Retry(Retry),
    /// a failed model call or a refused command
    Error(ErrorFrame),
    /// a language server's view of a file tango edited
    Diagnostics(Diagnostics),
    /// the session's working directory is gone
    CwdMissing(CwdMissing),
    /// a type this crate does not model: `raw` is the frame as it came
    Unknown { ty: String, raw: Value },
}

impl Frame {
    /// The frame's `type` string, as serve wrote it.
    pub fn kind(&self) -> &str {
        match self {
            Frame::Hello(_) => "hello",
            Frame::Stream(_) => "stream",
            Frame::Message => "message",
            Frame::TaskProgress(_) => "task_progress",
            Frame::Background(_) => "background",
            Frame::TrustRequest(_) => "trust_request",
            Frame::Steered(_) => "steered",
            Frame::Predict(_) => "predict",
            Frame::Notice(_) => "notice",
            Frame::ToolResult(_) => "tool_result",
            Frame::PermissionRequest(_) => "permission_request",
            Frame::SecretRequest(_) => "secret_request",
            Frame::TurnEnd(_) => "turn_end",
            Frame::BtwStream(_) => "btw_stream",
            Frame::Result(_) => "result",
            Frame::Retry(_) => "retry",
            Frame::Error(_) => "error",
            Frame::Diagnostics(_) => "diagnostics",
            Frame::CwdMissing(_) => "cwd_missing",
            Frame::Unknown { ty, .. } => ty,
        }
    }

    /// Parse a frame. Never fails: a type not modelled here is [`Frame::Unknown`].
    pub fn from_json(v: Value) -> Frame {
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("").to_string();
        match ty.as_str() {
            "hello" => Frame::Hello(Hello::read(&v)),
            "stream" => Frame::Stream(Stream::read(&v)),
            "message" => Frame::Message,
            "task_progress" => Frame::TaskProgress(TaskProgress::read(&v)),
            "background" => Frame::Background(Background::read(&v)),
            "trust_request" => Frame::TrustRequest(TrustRequest::read(&v)),
            "steered" => Frame::Steered(Steered::read(&v)),
            "predict" => Frame::Predict(Predict::read(&v)),
            "notice" => Frame::Notice(Notice::read(&v)),
            "tool_result" => Frame::ToolResult(ToolResult::read(&v)),
            "permission_request" => Frame::PermissionRequest(PermissionRequest::read(&v)),
            "secret_request" => Frame::SecretRequest(SecretRequest::read(&v)),
            "turn_end" => Frame::TurnEnd(TurnEnd::read(&v)),
            "btw_stream" => Frame::BtwStream(BtwStream::read(&v)),
            "result" => Frame::Result(Reply::read(&v)),
            "retry" => Frame::Retry(Retry::read(&v)),
            "error" => Frame::Error(ErrorFrame::read(&v)),
            "diagnostics" => Frame::Diagnostics(Diagnostics::read(&v)),
            "cwd_missing" => Frame::CwdMissing(CwdMissing::read(&v)),
            _ => Frame::Unknown { ty, raw: v },
        }
    }
}

impl From<Value> for Frame {
    fn from(v: Value) -> Frame {
        Frame::from_json(v)
    }
}

/// The opening frame.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hello {
    /// the protocol number a client checks to know the frame set it is talking to
    pub protocol: Option<u64>,
    /// the build that wrote it
    pub version: Option<String>,
    pub session_id: Option<String>,
    /// whether anything was ever said in, sent to or handed over to this session
    /// (one without is deleted when serve closes)
    pub holds_content: Option<bool>,
    pub model: Option<String>,
    /// the first id of the session's list; equal to `model` when one model is pinned
    pub model_home: Option<String>,
    /// the group name when the session walks a list
    pub model_group: Option<String>,
    /// the model the last one-shot switch used (`/lastmodel`), remembered across restarts
    pub last_one_shot_model: Option<String>,
    pub effort: Option<String>,
    /// the effort levels the model takes
    pub efforts: Vec<String>,
    pub mode: Option<String>,
    /// `/plan on` in force (carried across `/restart` through TANGO_PLAN)
    pub plan: Option<bool>,
    pub cwd: Option<String>,
    pub branch: Option<String>,
    pub session_name: Option<String>,
    pub session_alias: Option<String>,
    /// the session's active goal; absent when none is set
    pub goal: Option<String>,
    /// the interface-language setting (`auto`, `zh`, `en`)
    pub language: Option<String>,
    pub statusline: Option<String>,
    pub nvim_viewer: Option<String>,
    pub editor: Option<String>,
    pub theme: Option<String>,
    pub mouse: Option<bool>,
    pub bubble: Option<bool>,
    pub bubble_fill: Option<bool>,
    pub animations: Option<bool>,
    pub ascii: Option<bool>,
    pub clipboard: Option<String>,
    pub total_cost_usd: Option<f64>,
    pub context_tokens: Option<u64>,
    pub context_window: Option<u64>,
    /// the keymap (`/keymap`), as serve wrote it
    pub keys: Value,
    /// the tool list; clients count it and read names from it
    pub tools: Value,
    /// other sessions' tar snapshots idle for 7+ days: `sessions`, `bytes`, `days`
    pub stale_snapshots: Value,
    /// the config switch for the launch-time prune question
    pub snapshot_ask: Option<bool>,
    /// /flow and /discuss in force for this session: the client's badges say so at once
    pub flow: Option<bool>,
    pub flow_level: Option<String>,
    pub discuss: Option<bool>,
    /// the model a resumed discussion will return to; absent when it borrowed none
    pub model_before: Option<String>,
    /// the effort level the borrowed discussion model will return to
    pub effort_before: Option<String>,
}

impl Hello {
    fn read(v: &Value) -> Hello {
        Hello {
            protocol: num(v, "protocol"),
            version: text(v, "version"),
            session_id: text(v, "sessionId"),
            holds_content: flag(v, "holdsContent"),
            model: text(v, "model"),
            model_home: text(v, "modelHome"),
            model_group: text(v, "modelGroup"),
            last_one_shot_model: text(v, "lastOneShotModel"),
            effort: text(v, "effort"),
            efforts: strings(v, "efforts"),
            mode: text(v, "mode"),
            plan: flag(v, "plan"),
            cwd: text(v, "cwd"),
            branch: text(v, "branch"),
            session_name: text(v, "sessionName"),
            session_alias: text(v, "sessionAlias"),
            goal: text(v, "goal").filter(|g| !g.is_empty()),
            language: text(v, "language"),
            statusline: text(v, "statusline"),
            nvim_viewer: text(v, "nvimViewer"),
            editor: text(v, "editor"),
            theme: text(v, "theme"),
            mouse: flag(v, "mouse"),
            bubble: flag(v, "bubble"),
            bubble_fill: flag(v, "bubbleFill"),
            animations: flag(v, "animations"),
            ascii: flag(v, "ascii"),
            clipboard: text(v, "clipboard"),
            total_cost_usd: real(v, "totalCostUsd"),
            context_tokens: num(v, "contextTokens"),
            context_window: num(v, "contextWindow"),
            keys: v.get("keys").cloned().unwrap_or(Value::Null),
            tools: v.get("tools").cloned().unwrap_or(Value::Null),
            stale_snapshots: v.get("staleSnapshots").cloned().unwrap_or(Value::Null),
            flow: flag(v, "flow"),
            flow_level: text(v, "flowLevel"),
            discuss: flag(v, "discuss"),
            model_before: text(v, "modelBefore"),
            effort_before: text(v, "effortBefore"),
            snapshot_ask: flag(v, "snapshotAsk"),
        }
    }
}

/// A token delta of the running turn.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stream {
    pub event: Event,
}

/// What one `stream` frame carries: `text` or `thinking` deltas, or a tool call starting and
/// its arguments arriving piece by piece.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Event {
    /// `text`, `thinking`, `tool_call_start`, `tool_call_delta`, or a type this build ignores
    pub kind: Option<String>,
    pub delta: Option<String>,
    /// the tool call's id (`tool_call_start` / `tool_call_delta`)
    pub id: Option<String>,
    /// the tool's name (`tool_call_start`)
    pub name: Option<String>,
}

impl Stream {
    fn read(v: &Value) -> Stream {
        let ev = v.get("event").unwrap_or(&Value::Null);
        Stream {
            event: Event {
                kind: text(ev, "type"),
                delta: text(ev, "delta"),
                id: text(ev, "id"),
                name: text(ev, "name"),
            },
        }
    }
}

/// A sub-agent's step, on the line of the `task` call that started it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaskProgress {
    pub call_id: Option<String>,
    /// the host's id for this sub-agent run (`t1`, `t2`, …): a client files the task's
    /// inline log under it, so two concurrent tasks of one agent never share a log
    pub task_id: Option<String>,
    pub agent: Option<String>,
    pub step: Option<u64>,
    pub tool: Option<String>,
    pub detail: Option<String>,
    /// the resolved model id the sub-agent runs on — at start, after a failover, and on every step
    pub model: Option<String>,
    /// what this frame adds to the task's inline log: `start`, `step` (a tool call),
    /// `output` (its result), `text` (the child's public words) or `model` (a failover)
    pub kind: Option<String>,
    /// the full, already-redacted log text for this event — the whole command, the tool
    /// output, or the child's public text; `detail` stays the short one-line gist
    pub log: Option<String>,
    /// true for a `background: true` task: its progress belongs to the Background Center,
    /// not to a live foreground tool-call row
    pub background: bool,
    /// the child's own session id (also the Background Center worker item id)
    pub session_id: Option<String>,
}

impl TaskProgress {
    fn read(v: &Value) -> TaskProgress {
        TaskProgress {
            call_id: text(v, "callId"),
            task_id: text(v, "taskId"),
            agent: text(v, "agent"),
            step: num(v, "step"),
            tool: text(v, "tool"),
            detail: text(v, "detail"),
            model: text(v, "model"),
            kind: text(v, "kind"),
            log: text(v, "log"),
            background: flag(v, "background").unwrap_or(false),
            session_id: text(v, "sessionId"),
        }
    }
}

/// A live Background Center transition: one item of background work started or finished.
/// Exactly one `started` and one `finished` frame per item — the events are live transitions,
/// so a serve restart replays nothing for old history.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Background {
    /// `started` or `finished`
    pub event: Option<String>,
    /// the item, the same camelCase shape `background_list` returns
    pub item: Value,
    /// true when the item's completion policy is `continue`: the model channel still owes this
    /// item its reconciliation (the UI only shows the flag; the reconciliation is serve's)
    pub pending_reconcile: bool,
}

impl Background {
    fn read(v: &Value) -> Background {
        Background {
            event: text(v, "event"),
            item: v.get("item").cloned().unwrap_or(Value::Null),
            pending_reconcile: flag(v, "pendingReconcile").unwrap_or(false),
        }
    }
}

/// An undecided project's trust-gated config keys.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrustRequest {
    pub root: Option<String>,
    pub keys: Vec<String>,
    pub files: Vec<String>,
}

impl TrustRequest {
    fn read(v: &Value) -> TrustRequest {
        TrustRequest {
            root: text(v, "root"),
            keys: strings(v, "keys"),
            files: strings(v, "files"),
        }
    }
}

/// The sentence a steer continues the turn with. `text` is that sentence alone.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Steered {
    /// what the user's bubble shows (falling back to `text`, the words alone)
    pub display: Option<String>,
    pub text: Option<String>,
}

impl Steered {
    fn read(v: &Value) -> Steered {
        Steered {
            display: text(v, "display"),
            text: text(v, "text"),
        }
    }
}

/// The model's guess at the user's next line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Predict {
    /// 1 to 4 short lines, newlines already flattened to spaces, empties dropped
    pub options: Vec<String>,
}

impl Predict {
    fn read(v: &Value) -> Predict {
        Predict {
            options: strings(v, "options")
                .into_iter()
                .map(|o| o.replace('\n', " "))
                .filter(|o| !o.is_empty())
                .collect(),
        }
    }
}

/// A chat-line notice from serve.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Notice {
    pub text: Option<String>,
    /// set when a failover moved the model that will answer
    pub model: Option<String>,
    /// set when a one-shot model switch was applied to this prompt: the resolved model id,
    /// which the client remembers for `/lastmodel`
    pub one_shot_model: Option<String>,
    /// state restored by accepting a discussion: its confirm row is a prompt, so the change
    /// arrives as a notice rather than a `/discuss off` command result
    pub mode: Option<String>,
    pub discuss: Option<bool>,
    pub effort: Option<String>,
    pub efforts: Option<Vec<String>>,
    /// Goal reached its completion verdict and the server cleared it; clients must drop the badge.
    pub goal_cleared: Option<bool>,
    /// Fresh context fill after compaction, so clients update the meter without waiting for turn_end.
    pub context_tokens: Option<u64>,
    pub context_window: Option<u64>,
}

impl Notice {
    fn read(v: &Value) -> Notice {
        Notice {
            text: text(v, "text"),
            model: text(v, "model"),
            one_shot_model: text(v, "oneShotModel"),
            mode: text(v, "mode"),
            discuss: v["discuss"].as_bool(),
            effort: text(v, "effort"),
            efforts: v["efforts"].as_array().map(|_| strings(v, "efforts")),
            goal_cleared: v["goalCleared"].as_bool(),
            context_tokens: v["contextTokens"].as_u64(),
            context_window: v["contextWindow"].as_u64(),
        }
    }
}

/// The tool call a `tool_result` / `permission_request` is about.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolCall {
    pub id: Option<String>,
    pub name: Option<String>,
    /// the call's arguments, as the model wrote them
    pub input: Value,
}

impl ToolCall {
    fn read(v: Option<&Value>) -> ToolCall {
        let v = v.unwrap_or(&Value::Null);
        ToolCall {
            id: text(v, "id"),
            name: text(v, "name"),
            input: v.get("input").cloned().unwrap_or(Value::Null),
        }
    }
}

/// One finished tool call.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolResult {
    pub call: ToolCall,
    /// how long it ran
    pub ms: Option<u64>,
    pub is_error: bool,
    /// the output, cut by serve (4000 chars)
    pub output: Option<String>,
}

impl ToolResult {
    fn read(v: &Value) -> ToolResult {
        ToolResult {
            call: ToolCall::read(v.get("call")),
            ms: num(v, "ms"),
            is_error: flag(v, "isError").unwrap_or(false),
            output: text(v, "output"),
        }
    }
}

/// A tool call that needs the user's answer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PermissionRequest {
    pub call: ToolCall,
    /// the id the answer's `permission` command names
    pub request: Option<u64>,
    pub reason: Option<String>,
    /// one line the dialog shows
    pub brief: Option<String>,
    /// what answering `a` (always) saves as rules
    pub rules: Vec<String>,
}

impl PermissionRequest {
    fn read(v: &Value) -> PermissionRequest {
        PermissionRequest {
            call: ToolCall::read(v.get("call")),
            request: num(v, "request"),
            reason: text(v, "reason"),
            brief: text(v, "brief"),
            rules: strings(v, "rules"),
        }
    }
}

/// An `ask_secret` tool call waiting for the person to type a secret in a masked prompt.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SecretRequest {
    /// the id the answer's `secret_answer` command names
    pub request: Option<u64>,
    /// the env variable the value will be saved under
    pub name: Option<String>,
    /// one line shown above the masked input (which service this is for)
    pub prompt: Option<String>,
}

impl SecretRequest {
    fn read(v: &Value) -> SecretRequest {
        SecretRequest {
            request: num(v, "request"),
            name: text(v, "name"),
            prompt: text(v, "prompt"),
        }
    }
}

/// The end of a turn.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnEnd {
    pub total_cost_usd: Option<f64>,
    pub context_tokens: Option<u64>,
    /// the usage's input count, used when `contextTokens` is absent
    pub usage_input: Option<u64>,
    /// the usage's output count — the numerator of the client's tokens-per-second readout
    pub usage_output: Option<u64>,
    pub context_window: Option<u64>,
    /// the id the next prompt starts on
    pub model: Option<String>,
    /// The provider/model that produced this usage, which can differ after failover.
    pub model_id: Option<String>,
    /// false when the call was a quiet harness question (ask_quiet) that ran on a
    /// borrowed lane, not the session's own turn
    pub main: Option<bool>,
    /// the model request's own wall time in seconds — the denominator of the tps readout.
    /// Absent on a turn_end that came from a lane without a per-request clock.
    pub seconds: Option<f64>,
    /// the same amounts in CNY (the currency the bill is paid in), and whether the model's price
    /// is known at all. `costUsd`/`totalCostUsd` keep their meaning; these are added beside them.
    pub cost_cny: Option<f64>,
    pub total_cost_cny: Option<f64>,
    /// false when the model has no price table: the UI must say 未定价/unpriced, not `0.00`
    pub cost_priced: Option<bool>,
    /// USD→CNY used for those figures
    pub cny_rate: Option<f64>,
    /// this round's own cost (reset at the start of each prompt), so the status bar can show
    /// the turn and the session side by side
    pub turn_cost_usd: Option<f64>,
    pub turn_cost_cny: Option<f64>,
}

impl TurnEnd {
    fn read(v: &Value) -> TurnEnd {
        TurnEnd {
            total_cost_usd: real(v, "totalCostUsd"),
            context_tokens: num(v, "contextTokens"),
            usage_input: num(v.get("usage").unwrap_or(&Value::Null), "input"),
            usage_output: num(v.get("usage").unwrap_or(&Value::Null), "output"),
            context_window: num(v, "contextWindow"),
            model: text(v, "model"),
            model_id: text(v, "modelId"),
            main: v.get("main").and_then(Value::as_bool),
            seconds: v.get("seconds").and_then(Value::as_f64),
            cost_cny: real(v, "costCny"),
            total_cost_cny: real(v, "totalCostCny"),
            cost_priced: v.get("costPriced").and_then(Value::as_bool),
            cny_rate: real(v, "cnyRate"),
            turn_cost_usd: real(v, "turnCostUsd"),
            turn_cost_cny: real(v, "turnCostCny"),
        }
    }
}

/// A side question's delta, tagged with the id the `btw` command answered with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BtwStream {
    pub id: Option<u64>,
    pub event: Event,
}

impl BtwStream {
    fn read(v: &Value) -> BtwStream {
        let ev = v.get("event").unwrap_or(&Value::Null);
        BtwStream {
            id: num(v, "id"),
            event: Event {
                kind: text(ev, "type"),
                delta: text(ev, "delta"),
                id: text(ev, "id"),
                name: text(ev, "name"),
            },
        }
    }
}

/// A command's answer. `data` is the command's own payload: its shape is the command's, not
/// the protocol's, so it stays JSON here.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reply {
    pub id: Option<u64>,
    pub ok: bool,
    pub data: Value,
    pub error: Option<String>,
}

impl Reply {
    fn read(v: &Value) -> Reply {
        Reply {
            id: num(v, "id"),
            ok: flag(v, "ok").unwrap_or(false),
            data: v.get("data").cloned().unwrap_or(Value::Null),
            error: text(v, "error"),
        }
    }
}

/// A model call that failed before any output and is retried.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Retry {
    pub attempt: Option<u64>,
    pub max: Option<u64>,
    /// e.g. `HTTP 503`, `connection reset [ECONNRESET]`
    pub reason: Option<String>,
    /// the line to show, when serve wrote one
    pub text: Option<String>,
}

impl Retry {
    fn read(v: &Value) -> Retry {
        Retry {
            attempt: num(v, "attempt"),
            max: num(v, "max"),
            reason: text(v, "reason"),
            text: text(v, "text"),
        }
    }
}

/// A failed model call or a refused command.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ErrorFrame {
    pub message: Option<String>,
    /// the session cannot go on: the client shows it and exits
    pub fatal: Option<bool>,
}

impl ErrorFrame {
    fn read(v: &Value) -> ErrorFrame {
        ErrorFrame {
            message: text(v, "message"),
            fatal: flag(v, "fatal"),
        }
    }
}

/// A language server's view of one file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Diagnostics {
    pub file: Option<String>,
    /// `{severity, line, col, message, ...}` per problem; the shape is the language server's
    pub problems: Value,
}

impl Diagnostics {
    fn read(v: &Value) -> Diagnostics {
        Diagnostics {
            file: text(v, "file"),
            problems: v.get("problems").cloned().unwrap_or(Value::Null),
        }
    }
}

/// The session's working directory is gone.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CwdMissing {
    pub cwd: Option<String>,
    /// directories used before, to offer
    pub dirs: Vec<String>,
}

impl CwdMissing {
    fn read(v: &Value) -> CwdMissing {
        CwdMissing {
            cwd: text(v, "cwd"),
            dirs: strings(v, "dirs"),
        }
    }
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(String::from)
}

fn flag(v: &Value, key: &str) -> Option<bool> {
    v.get(key).and_then(Value::as_bool)
}

fn num(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

fn real(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64)
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_frame_type_serve_writes_parses_into_its_own_shape() {
        let f = Frame::from_json(json!({"type": "hello", "sessionId": "s1", "model": "m", "protocol": 3}));
        assert_eq!(f.kind(), "hello");
        let Frame::Hello(h) = f else { panic!("{f:?}") };
        assert_eq!(h.session_id.as_deref(), Some("s1"));
        assert_eq!(h.model.as_deref(), Some("m"));
        assert_eq!(h.protocol, Some(3));

        let Frame::Stream(s) = Frame::from_json(json!({"type":"stream","event":{"type":"tool_call_delta","id":"c1","delta":"{\"a\""}})) else { panic!() };
        assert_eq!(s.event.kind.as_deref(), Some("tool_call_delta"));
        assert_eq!(s.event.id.as_deref(), Some("c1"));
        assert_eq!(s.event.delta.as_deref(), Some("{\"a\""));

        assert_eq!(Frame::from_json(json!({"type": "message"})), Frame::Message);

        let Frame::TaskProgress(tp) = Frame::from_json(json!({"type":"task_progress","callId":"c","agent":"explore","step":3,"tool":"grep","detail":"find it"})) else { panic!() };
        assert_eq!((tp.step, tp.agent.as_deref(), tp.tool.as_deref()), (Some(3), Some("explore"), Some("grep")));
        assert_eq!((tp.task_id.as_deref(), tp.kind.as_deref(), tp.log.as_deref()), (None, None, None));
        assert!(!tp.background && tp.session_id.is_none());
        let Frame::TaskProgress(tp) = Frame::from_json(json!({"type":"task_progress","callId":"c","taskId":"t2","agent":"explore","step":4,"tool":"bash","detail":"ls","kind":"output","log":"a\nb"})) else { panic!() };
        assert_eq!(tp.task_id.as_deref(), Some("t2"));
        assert_eq!(tp.kind.as_deref(), Some("output"));
        assert_eq!(tp.log.as_deref(), Some("a\nb"));
        let Frame::TaskProgress(tp) = Frame::from_json(json!({"type":"task_progress","callId":"cbg","taskId":"t3","agent":"general","step":1,"tool":"bash","kind":"step","background":true,"sessionId":"sub-9"})) else { panic!() };
        assert!(tp.background);
        assert_eq!(tp.session_id.as_deref(), Some("sub-9"));

        let Frame::TrustRequest(tr) = Frame::from_json(json!({"type":"trust_request","root":"/p","keys":["a","b"],"files":["x"]})) else { panic!() };
        assert_eq!(tr.root.as_deref(), Some("/p"));
        assert_eq!(tr.keys, ["a", "b"]);
        assert_eq!(tr.files, ["x"]);

        let Frame::Steered(st) = Frame::from_json(json!({"type":"steered","display":"both","text":"new"})) else { panic!() };
        assert_eq!(st.display.as_deref(), Some("both"));

        let Frame::Predict(p) = Frame::from_json(json!({"type":"predict","options":["one\ntwo","",  " three "]}) ) else { panic!() };
        assert_eq!(p.options, ["one two", " three "], "newlines flatten, empties drop");

        let Frame::Notice(n) = Frame::from_json(json!({"type":"notice","text":"hi","contextTokens":1234,"contextWindow":80000})) else { panic!() };
        assert_eq!(n.context_tokens, Some(1234));
        assert_eq!(n.context_window, Some(80000));
        let Frame::Notice(n) = Frame::from_json(json!({"type":"notice","text":"hi"})) else { panic!() };
        assert_eq!(n.text.as_deref(), Some("hi"));
        let Frame::Notice(done) = Frame::from_json(json!({"type":"notice","text":"✓ Goal done","goalCleared":true})) else { panic!() };
        assert_eq!(done.goal_cleared, Some(true));

        let Frame::ToolResult(tr) = Frame::from_json(json!({"type":"tool_result","call":{"id":"c1","name":"bash","input":{"command":"ls"}},"ms":12,"isError":true,"output":"no"})) else { panic!() };
        assert_eq!(tr.call.name.as_deref(), Some("bash"));
        assert_eq!(tr.call.input["command"], "ls");
        assert_eq!((tr.ms, tr.is_error, tr.output.as_deref()), (Some(12), true, Some("no")));

        let Frame::PermissionRequest(pr) = Frame::from_json(json!({"type":"permission_request","request":7,"call":{"name":"bash","input":{"command":"rm"}},"reason":"writes","brief":"remove","rules":["bash(rm)"]})) else { panic!() };
        assert_eq!(pr.request, Some(7));
        assert_eq!(pr.call.input["command"], "rm");
        assert_eq!(pr.rules, ["bash(rm)"]);

        let Frame::SecretRequest(sr) = Frame::from_json(json!({"type":"secret_request","request":3,"name":"LOCAL_X_API_KEY","prompt":"key for ollama"})) else { panic!() };
        assert_eq!((sr.request, sr.name.as_deref(), sr.prompt.as_deref()), (Some(3), Some("LOCAL_X_API_KEY"), Some("key for ollama")));

        let Frame::TurnEnd(te) = Frame::from_json(json!({"type":"turn_end","totalCostUsd":0.25,"contextTokens":900,"contextWindow":200000,"usage":{"input":1000}})) else { panic!() };
        assert_eq!(te.total_cost_usd, Some(0.25));
        assert_eq!((te.context_tokens, te.usage_input, te.context_window), (Some(900), Some(1000), Some(200000)));

        let Frame::BtwStream(bs) = Frame::from_json(json!({"type":"btw_stream","id":4,"event":{"type":"text","delta":"x"}})) else { panic!() };
        assert_eq!((bs.id, bs.event.kind.as_deref(), bs.event.delta.as_deref()), (Some(4), Some("text"), Some("x")));

        let Frame::Result(r) = Frame::from_json(json!({"type":"result","id":9,"ok":true,"data":{"a":1}})) else { panic!() };
        assert_eq!((r.id, r.ok, r.data["a"].as_u64()), (Some(9), true, Some(1)));

        let Frame::Retry(rt) = Frame::from_json(json!({"type":"retry","attempt":1,"max":3,"reason":"HTTP 503","text":"⟳"})) else { panic!() };
        assert_eq!((rt.attempt, rt.max, rt.reason.as_deref()), (Some(1), Some(3), Some("HTTP 503")));

        let Frame::Error(e) = Frame::from_json(json!({"type":"error","message":"boom","fatal":true})) else { panic!() };
        assert_eq!((e.message.as_deref(), e.fatal), (Some("boom"), Some(true)));

        let Frame::Diagnostics(dg) = Frame::from_json(json!({"type":"diagnostics","file":"a.ts","problems":[{"line":1}]})) else { panic!() };
        assert_eq!(dg.file.as_deref(), Some("a.ts"));
        assert_eq!(dg.problems[0]["line"], 1);

        let Frame::CwdMissing(cm) = Frame::from_json(json!({"type":"cwd_missing","cwd":"/gone","dirs":["/a"]})) else { panic!() };
        assert_eq!(cm.cwd.as_deref(), Some("/gone"));
        assert_eq!(cm.dirs, ["/a"]);
    }

    #[test]
    fn a_missing_or_wrongly_typed_field_is_none_and_the_rest_survives() {
        let Frame::ToolResult(tr) = Frame::from_json(json!({"type":"tool_result","call":{"name":5,"input":{"x":1}},"ms":"fast","output":"out"})) else { panic!() };
        assert_eq!(tr.call.name, None, "a number where a name belonged");
        assert_eq!(tr.call.input["x"], 1, "the other fields are still there");
        assert_eq!(tr.ms, None);
        assert_eq!(tr.output.as_deref(), Some("out"));

        let Frame::Hello(h) = Frame::from_json(json!({"type":"hello"})) else { panic!() };
        assert_eq!(h, Hello::default(), "nothing said, nothing invented");
    }

    #[test]
    fn a_type_this_build_does_not_model_keeps_its_raw_json() {
        let f = Frame::from_json(json!({"type":"from_the_future","x":[1,2]}));
        let Frame::Unknown { ty, raw } = &f else { panic!("{f:?}") };
        assert_eq!(ty, "from_the_future");
        assert_eq!(raw["x"][1], 2);
        assert_eq!(f.kind(), "from_the_future");

        let Frame::Unknown { ty, .. } = Frame::from_json(json!({"no_type": true})) else { panic!() };
        assert_eq!(ty, "");
    }

    #[test]
    fn a_value_converts_into_a_frame() {
        let f: Frame = json!({"type":"notice","text":"t"}).into();
        assert_eq!(
            f,
            Frame::Notice(Notice {
                text: Some("t".into()),
                model: None,
                one_shot_model: None,
                mode: None,
                discuss: None,
                effort: None,
                efforts: None,
                goal_cleared: None,
                context_tokens: None,
                context_window: None,
            })
        );
    }

    #[test]
    fn values_never_typed_by_a_field_keep_their_own_shape() {
        // the pieces whose shape belongs to another layer: keymap, tool list, snapshots
        let Frame::Hello(h) = Frame::from_json(json!({"type":"hello","keys":{"submit":"enter"},"tools":[{"name":"bash"}],"staleSnapshots":{"sessions":2}})) else { panic!() };
        assert_eq!(h.keys["submit"], "enter");
        assert_eq!(h.tools[0]["name"], "bash");
        assert_eq!(h.stale_snapshots["sessions"], 2);
    }

    #[test]
    fn a_background_frame_carries_the_event_the_item_and_the_reconcile_flag() {
        let f = Frame::from_json(json!({
            "type": "background", "event": "finished",
            "item": {"uid": "process:4321:1700000000000", "id": "p1", "kind": "process",
                     "title": "printf done", "cwd": "/w", "status": "done",
                     "startedAt": "2026-12-19T01:00:00.000Z", "endedAt": "2026-12-19T01:00:01.000Z",
                     "pid": 4321, "sessionId": null, "worktree": null, "logFile": "/l.jsonl",
                     "unread": false, "onComplete": "continue"},
            "pendingReconcile": true,
        }));
        assert_eq!(f.kind(), "background");
        let Frame::Background(b) = f else { panic!("{f:?}") };
        assert_eq!(b.event.as_deref(), Some("finished"));
        assert!(b.pending_reconcile, "onComplete continue → the flag is true");
        assert_eq!(b.item["uid"], "process:4321:1700000000000");
        assert_eq!(b.item["kind"], "process");
        assert_eq!(b.item["status"], "done");
        assert_eq!(b.item["pid"], 4321);
        assert_eq!(b.item["onComplete"], "continue");

        // a started frame of a task item, notify policy: the flag is false
        let Frame::Background(b) = Frame::from_json(json!({
            "type": "background", "event": "started",
            "item": {"uid": "task:bg1", "kind": "bg", "status": "running",
                     "startedAt": "2026-12-19T01:00:00.000Z", "onComplete": "notify"},
            "pendingReconcile": false,
        })) else { panic!() };
        assert_eq!(b.event.as_deref(), Some("started"));
        assert!(!b.pending_reconcile);
        assert_eq!((&b.item["uid"], &b.item["kind"], &b.item["status"]),
                   (&json!("task:bg1"), &json!("bg"), &json!("running")));

        // lenient: nothing said, nothing invented
        let Frame::Background(b) = Frame::from_json(json!({"type": "background"})) else { panic!() };
        assert_eq!(b, Background::default());
    }
}
