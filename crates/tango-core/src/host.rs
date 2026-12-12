//! Assembly of a live agent (src/host.ts): the HTTP model transport, the tool set (built-ins,
//! MCP bridges, `task`), and the event bus with its listeners — lifecycle hooks, the permission
//! gate, checkpoints, project diagnostics — plus whatever the serve adds (frames out).
use crate::agent::{
    Agent, ContextSource, EventSink, Inbox, LiveContext, ModelError, ModelStream, Shared, ToolExec,
};
use crate::hooks::{run_hooks, HookCommand};
use crate::permissions::{decide, parse_rule, AllowRule, Decision};
use crate::session::SessionStore;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// The hook events, one test per event, through the real bus (a child module of this file, so it
/// can build a `HostBus` directly); hook-guard counts an event as covered when a test names it.
#[cfg(test)]
#[path = "host_hook_tests.rs"]
mod hook_event_tests;

pub const READ_TOOLS: &[&str] = &[
    "read",
    "grep",
    "find",
    "ls",
    "web_search",
    "web_fetch",
    "office_read",
    "diff",
    "session_search",
    "process_logs",
    "process_list",
    "schedule_list",
    "lsp",
];

// ---------- model transport ----------

pub struct HttpModel;

impl ModelStream for HttpModel {
    fn stream(
        &mut self,
        spec: &Value,
        req: &Value,
        abort: &Arc<AtomicBool>,
        on_event: &mut dyn FnMut(&Value),
        on_retry: &mut dyn FnMut(Value),
    ) -> Result<Value, ModelError> {
        if let Err(e) = crate::registry::adapter_for(spec) {
            return Err(ModelError::Other(e));
        }
        let r = crate::transport::Request {
            spec,
            req,
            retries: req["retries"].as_f64(),
            abort: abort.clone(),
        };
        crate::transport::stream(&r, on_event, on_retry).map_err(|e| {
            if e.aborted {
                ModelError::Aborted
            } else if e.started {
                ModelError::Started(e.message)
            } else if let Some(d) = e.blocked {
                ModelError::Blocked {
                    spec_id: spec["id"].as_str().unwrap_or("?").to_string(),
                    detail: d,
                }
            } else {
                ModelError::Other(e.message)
            }
        })
    }
}

// ---------- plugins ----------

pub struct Plugins {
    pub list: Vec<Value>,
    pub before_tool: Vec<String>,
    pub after_tool: Vec<String>,
    pub lifecycle: Vec<Value>,
}

/// ~/.tango/plugins/<name>/plugin.json: hooks chain in (sorted by dir name); enabled:false skips.
pub fn load_plugin_hooks() -> Plugins {
    let mut p = Plugins {
        list: vec![],
        before_tool: vec![],
        after_tool: vec![],
        lifecycle: vec![],
    };
    let dir = crate::paths::tango_dir().join("plugins");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return p;
    };
    let mut names: Vec<String> = rd
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != ".DS_Store")
        .collect();
    names.sort();
    for name in names {
        let meta: Value = match std::fs::read_to_string(dir.join(&name).join("plugin.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
        {
            Some(m) => m,
            None => {
                p.list.push(
                    json!({"name": name, "description": "plugin.json 解析失败", "enabled": false}),
                );
                continue;
            }
        };
        let enabled = meta["enabled"] != json!(false);
        p.list.push(json!({"name": meta["name"].as_str().unwrap_or(&name), "description": meta["description"].as_str().unwrap_or(""), "enabled": enabled}));
        if !enabled {
            continue;
        }
        if let Some(s) = meta["hooks"]["beforeTool"].as_str() {
            p.before_tool.push(s.to_string());
        }
        if let Some(s) = meta["hooks"]["afterTool"].as_str() {
            p.after_tool.push(s.to_string());
        }
        if meta["hooks"].is_object() {
            p.lifecycle.push(meta["hooks"].clone());
        }
    }
    p
}

/// A legacy before/after hook script: `sh -c` with the payload on stdin; failures only warn.
fn run_legacy_hook(script: &str, payload: &Value) {
    let script = script.to_string();
    let payload = payload.to_string();
    std::thread::spawn(move || {
        let sh = crate::shell::shell_invocation(&script, true, true);
        let stdin = crate::shell::hook_stdin(&payload);
        let extra: BTreeMap<String, String> = stdin.env.iter().cloned().collect();
        let child = std::process::Command::new(&sh.file)
            .args(&sh.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .envs(crate::env_file::child_env(&extra))
            .spawn();
        let Ok(mut child) = child else { return };
        if let Some(mut si) = child.stdin.take() {
            use std::io::Write;
            if let Some(p) = &stdin.payload {
                let _ = si.write_all(p.as_bytes());
            }
        }
        let t0 = std::time::Instant::now();
        loop {
            if let Ok(Some(st)) = child.try_wait() {
                if !st.success() {
                    let mut err = String::new();
                    if let Some(mut e) = child.stderr.take() {
                        use std::io::Read;
                        let _ = e.read_to_string(&mut err);
                    }
                    eprintln!(
                        "{}",
                        format!(
                            "[hook] exit {}: {err}",
                            st.code()
                                .map(|c| c.to_string())
                                .unwrap_or_else(|| "null".into())
                        )
                        .chars()
                        .take(500)
                        .collect::<String>()
                    );
                }
                if let Some(f) = &stdin.file {
                    let _ = std::fs::remove_file(f);
                }
                return;
            }
            if t0.elapsed() > std::time::Duration::from_secs(5) {
                let _ = child.kill();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    });
}

// ---------- tools ----------

/// A bridged MCP tool: the server's own name for it and the server.
pub struct McpTool {
    pub schema: Value,
    pub server: Arc<crate::mcp::McpServer>,
    pub remote_name: String,
}

/// Runs a `task` sub-agent: (def, input, callId, abort) → tool result.
pub type TaskRunner =
    Arc<dyn Fn(&crate::task::SubAgentDef, &Value, &str, &Arc<AtomicBool>) -> Value + Send + Sync>;

pub struct Toolset {
    pub mcp: Shared<Vec<McpTool>>,
    pub sub_agents: Vec<Value>,
    /// None: a sub-agent's set (no task, maybe read-only)
    pub task: Option<TaskRunner>,
    pub readonly: bool,
}

impl Toolset {
    fn builtin_allowed(&self, name: &str) -> bool {
        !self.readonly || READ_TOOLS.contains(&name)
    }
    pub fn sub_agent_readonly(&self, name: &str) -> Option<bool> {
        crate::task::all_sub_agents(&self.sub_agents)
            .iter()
            .find(|d| d.name == name)
            .map(|d| d.readonly)
    }
}

impl ToolExec for Toolset {
    fn has(&self, name: &str) -> bool {
        (name == "task" && self.task.is_some())
            || (crate::toolbox::builtin_schemas()
                .iter()
                .any(|s| s["name"] == name)
                && self.builtin_allowed(name))
            || (!self.readonly
                && self
                    .mcp
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|t| t.schema["name"] == name))
    }
    fn schemas(&self) -> Vec<Value> {
        let mut out: Vec<Value> = crate::toolbox::builtin_schemas()
            .into_iter()
            .filter(|s| self.builtin_allowed(s["name"].as_str().unwrap_or("")))
            .collect();
        if self.task.is_some() {
            out.push(json!({
                "name": "task",
                "description": crate::task::description(&crate::task::all_sub_agents(&self.sub_agents)),
                "input": {"type":"object","properties":{
                    "agent":{"type":"string","description":"Sub-agent name (default explore)"},
                    "description":{"type":"string","description":"Short label, e.g. \"find the auth middleware\""},
                    "prompt":{"type":"string","description":"Complete, self-contained instructions and what to report back"},
                    "background":{"type":"boolean","description":"Run without waiting (read-only agents only; reasoner always returns its report inline)"}
                },"required":["description","prompt"]}
            }));
        }
        if !self.readonly {
            out.extend(self.mcp.lock().unwrap().iter().map(|t| t.schema.clone()));
        }
        out
    }
    fn writes(&self, name: &str, input: &Value) -> bool {
        crate::toolbox::writes_workspace(name, input, &|a| self.sub_agent_readonly(a))
    }
    fn execute(
        &mut self,
        name: &str,
        input: &Value,
        cwd: &str,
        session_id: &str,
        abort: &Arc<AtomicBool>,
        deadline: Option<std::time::Instant>,
    ) -> Result<Value, String> {
        if name == "task" {
            if let Some(run) = &self.task {
                return Ok(run_task(run, &self.sub_agents, input, abort));
            }
        }
        if let Some(r) = crate::toolbox::execute(name, input, cwd, session_id, Some(abort), deadline) {
            return Ok(r);
        }
        let hit = self
            .mcp
            .lock()
            .unwrap()
            .iter()
            .find(|t| t.schema["name"] == name)
            .map(|t| (t.server.clone(), t.remote_name.clone()));
        match hit {
            Some((server, remote)) => {
                let r = server.call_tool(
                    &remote,
                    if input.is_object() {
                        input.clone()
                    } else {
                        json!({})
                    },
                );
                Ok(json!({"content":[{"type":"text","text":r["text"]}],"isError":r["isError"]}))
            }
            None => Err(format!("unknown tool: {name}")),
        }
    }
}

struct RunnerDeps<'a> {
    run: &'a TaskRunner,
    subs: &'a [Value],
    abort: &'a Arc<AtomicBool>,
}
impl crate::task::TaskDeps for RunnerDeps<'_> {
    fn sub_agents(&self) -> Vec<Value> {
        self.subs.to_vec()
    }
    fn run(&self, def: &crate::task::SubAgentDef, input: &Value) -> crate::task::TaskRunResult {
        // Only start() can set the internal thread flag. Tool input is not trusted.
        let mut foreground = input.clone();
        foreground["__background"] = json!(false);
        let r = (self.run)(def, &foreground, "", self.abort);
        crate::task::TaskRunResult {
            text: r["text"].as_str().unwrap_or("").to_string(),
            session_id: r["sessionId"].as_str().unwrap_or("").to_string(),
            ok: r["ok"] == json!(true),
        }
    }
    fn start(&self, def: &crate::task::SubAgentDef, input: &Value) -> Result<String, String> {
        let mut i = input.clone();
        i["__background"] = json!(true);
        let r = (self.run)(def, &i, "", self.abort);
        match r["error"].as_str() {
            Some(e) => Err(e.to_string()),
            None => Ok(r["id"].as_str().unwrap_or("").to_string()),
        }
    }
}

fn run_task(run: &TaskRunner, subs: &[Value], input: &Value, abort: &Arc<AtomicBool>) -> Value {
    crate::task::execute(&RunnerDeps { run, subs, abort }, input)
}

// ---------- permission state ----------

pub type AskFn = Arc<dyn Fn(&Value, &str) -> bool + Send + Sync>;

/// What /permissions, /plan, /mode, /add-dir change while a turn may be running.
pub struct PermState {
    pub mode: String,
    pub rules: Vec<String>,
    pub extra_dirs: Vec<String>,
    pub plan: bool,
    /// None: nobody can answer (headless) — an ask denies
    pub ask: Option<AskFn>,
    /// runs before each decision: rules follow config files and the current directory
    pub refresh: Option<Arc<dyn Fn() + Send + Sync>>,
    /// the CLI's one process-wide perm: the first agent assembled sets rules/extraDirs from its config
    pub rules_set: bool,
}

impl PermState {
    pub fn new(mode: &str) -> Self {
        PermState {
            mode: mode.into(),
            rules: vec![],
            extra_dirs: vec![],
            plan: false,
            ask: None,
            refresh: None,
            rules_set: false,
        }
    }
    pub fn parsed_rules(&self) -> Vec<AllowRule> {
        self.rules
            .iter()
            .filter_map(|r| parse_rule(r).ok())
            .collect()
    }
}

// ---------- the event bus ----------

/// Out-of-band listeners the serve adds (frames): called for every event, after the host's own.
pub type Listener = Box<dyn FnMut(&str, &mut Value) + Send>;

pub struct HostBus {
    pub hooks: BTreeMap<String, Vec<HookCommand>>,
    pub before_chain: Vec<String>,
    pub after_chain: Vec<String>,
    pub perm: Shared<PermState>,
    pub live: Shared<crate::agent::Live>,
    pub inbox: Shared<Inbox>,
    pub store: Shared<SessionStore>,
    pub project_dir: Option<String>,
    pub resumed: bool,
    /// a `task` sub-agent: tool hooks only; no checkpoints; its own read-only flag
    pub sub_readonly: Option<bool>,
    pub checkpoints: bool,
    pub lsp_diagnostics: bool,
    pub sub_agents: Vec<Value>,
    pub listeners: Vec<Listener>,
    /// LSP diagnostics land later, from a watcher thread: they go straight to this sink
    pub on_diagnostics: Option<Arc<dyn Fn(Value) + Send + Sync>>,
    /// the turn's interrupt (Ctrl+C): hooks and checkpoints behind it are stopped and skipped
    pub abort: Option<Arc<AtomicBool>>,
    session_started: bool,
    cp_armed: bool,
    cp_dirty: bool,
}

fn result_text(result: &Value) -> String {
    result["content"]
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
                .collect::<String>()
        })
        .unwrap_or_default()
}
fn take_chars(s: &str, n: usize) -> String {
    crate::jsstr::take16(s, n)
}

impl HostBus {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: &Value,
        perm: Shared<PermState>,
        live: Shared<crate::agent::Live>,
        inbox: Shared<Inbox>,
        store: Shared<SessionStore>,
        project_dir: Option<String>,
        sub_readonly: Option<bool>,
    ) -> Self {
        let plugins = load_plugin_hooks();
        let mut sources = vec![cfg["hooks"].clone()];
        sources.extend(plugins.lifecycle.iter().cloned());
        let mut before_chain: Vec<String> = cfg["hooks"]["beforeTool"]
            .as_str()
            .map(|s| vec![s.to_string()])
            .unwrap_or_default();
        before_chain.extend(plugins.before_tool);
        let mut after_chain: Vec<String> = cfg["hooks"]["afterTool"]
            .as_str()
            .map(|s| vec![s.to_string()])
            .unwrap_or_default();
        after_chain.extend(plugins.after_tool);
        let resumed = store.lock().unwrap().message_count() > 0;
        HostBus {
            hooks: crate::hooks::merge_hook_configs(&sources),
            before_chain,
            after_chain,
            perm,
            live,
            inbox,
            store,
            project_dir,
            resumed,
            sub_readonly,
            checkpoints: sub_readonly.is_none() && crate::misc::checkpoint_enabled(cfg),
            lsp_diagnostics: cfg["lspDiagnostics"] != json!(false),
            sub_agents: cfg["subAgents"].as_array().cloned().unwrap_or_default(),
            listeners: vec![],
            on_diagnostics: None,
            abort: None,
            session_started: false,
            cp_armed: false,
            cp_dirty: false,
        }
    }

    fn cwd(&self) -> String {
        self.live.lock().unwrap().cwd.clone()
    }
    fn session_id(&self) -> String {
        self.store.lock().unwrap().id.clone()
    }
    fn has(&self, ev: &str) -> bool {
        self.hooks.get(ev).map(|v| !v.is_empty()).unwrap_or(false)
    }
    /// The turn was interrupted (Ctrl+C). What is still queued behind that — hooks, the
    /// legacy chains, a checkpoint — is the turn's own work and stops with it.
    fn aborted(&self) -> bool {
        self.abort
            .as_ref()
            .is_some_and(|a| a.load(Ordering::Relaxed))
    }
    fn run(&self, ev: &str, payload: Value, tool: Option<&str>) -> crate::hooks::HookOutcome {
        let cwd = self.cwd();
        let mut p = json!({"session_id": self.session_id(), "cwd": cwd});
        if let (Some(m), Some(extra)) = (p.as_object_mut(), payload.as_object()) {
            for (k, v) in extra {
                m.insert(k.clone(), v.clone());
            }
        }
        run_hooks(
            &self.hooks,
            ev,
            &p,
            &cwd,
            tool,
            Some(self.project_dir.as_deref().unwrap_or(&cwd)),
            // the session's last words are said even when the user is leaving with an interrupt
            // pending; every other hook belongs to the turn the interrupt ends
            if ev == "SessionEnd" {
                None
            } else {
                self.abort.as_ref()
            },
        )
    }
    fn later(&self, r: &crate::hooks::HookOutcome) {
        for c in &r.context {
            crate::agent::add_context(&self.inbox, c);
        }
    }
    fn stop(&self, reason: &str) {
        crate::agent::request_stop(&self.inbox, reason);
    }
    fn warn(ev: &str, block: &Option<String>) {
        if let Some(b) = block {
            eprint!("{}", take_chars(&format!("[hook {ev}] {b}\n"), 500));
        }
    }
    fn writes(&self, name: &str, input: &Value) -> bool {
        crate::toolbox::writes_workspace(name, input, &|a| {
            crate::task::all_sub_agents(&self.sub_agents)
                .iter()
                .find(|d| d.name == a)
                .map(|d| d.readonly)
        })
    }
}

const SEVERITY: [&str; 4] = ["error", "warning", "info", "hint"];

/// Raw LSP Diagnostics → problems, errors first then by position; at most 200.
pub fn to_problems(raw: &Value) -> Vec<Value> {
    let mut out: Vec<(usize, u64, u64, Value)> = Vec::new();
    for d in raw.as_array().unwrap_or(&vec![]) {
        if !d.is_object() {
            continue;
        }
        let msg = crate::jsstr::take16(
            crate::jsstr::trim(&crate::jsstr::collapse_ws(
                d["message"].as_str().unwrap_or(""),
            )),
            400,
        );
        if msg.is_empty() {
            continue;
        }
        let rank = d["severity"]
            .as_u64()
            .filter(|n| (1..=4).contains(n))
            .map(|n| n as usize - 1)
            .unwrap_or(0);
        let line = (d["range"]["start"]["line"].as_u64().unwrap_or(0) + 1).max(1);
        let col = (d["range"]["start"]["character"].as_u64().unwrap_or(0) + 1).max(1);
        let mut p = json!({"line": line, "col": col, "severity": SEVERITY[rank], "message": msg});
        let code = match &d["code"] {
            Value::Null => None,
            Value::Object(o) => o.get("value").map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            }),
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        };
        if let Some(c) = code.filter(|c| !c.is_empty()) {
            p["code"] = json!(c);
        }
        if let Some(s) = d["source"].as_str().filter(|s| !s.is_empty()) {
            p["source"] = json!(s);
        }
        out.push((rank, line, col, p));
    }
    out.sort_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));
    out.into_iter().take(200).map(|x| x.3).collect()
}

fn real(p: &std::path::Path) -> std::path::PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

impl HostBus {
    fn after_tool(&mut self, payload: &mut Value) {
        let call = payload["call"].clone();
        let name = call["name"].as_str().unwrap_or("").to_string();
        if self.has("PostToolUse") {
            let text = take_chars(&result_text(&payload["result"]), 20_000);
            let is_err = payload["result"]["isError"] == json!(true);
            let r = self.run("PostToolUse", json!({"tool_name": name, "tool_input": call["input"], "tool_response": {"text": text, "is_error": is_err}}), Some(&name));
            push_text(
                payload,
                r.block
                    .as_ref()
                    .map(|b| format!("\n[PostToolUse hook] {b}")),
            );
            for c in &r.context {
                push_text(payload, Some(format!("\n[PostToolUse hook context] {c}")));
            }
            if let Some(s) = &r.stop {
                self.stop(s);
            }
        }
        if self.has("PostToolUseFailure") && payload["result"]["isError"] == json!(true) {
            let error = take_chars(&result_text(&payload["result"]), 20_000);
            let r = self.run(
                "PostToolUseFailure",
                json!({"tool_name": name, "tool_input": call["input"], "error": error}),
                Some(&name),
            );
            push_text(
                payload,
                r.block
                    .as_ref()
                    .map(|b| format!("\n[PostToolUseFailure hook] {b}")),
            );
            for c in &r.context {
                push_text(
                    payload,
                    Some(format!("\n[PostToolUseFailure hook context] {c}")),
                );
            }
            if let Some(s) = &r.stop {
                self.stop(s);
            }
        }
        let edited =
            (name == "write" || name == "edit") && payload["result"]["isError"] != json!(true);
        let path = call["input"]["path"].as_str().map(String::from);
        if edited {
            if let Some(path) = &path {
                let text = crate::diagnostics::diagnostics_for(path, &self.cwd());
                if !text.is_empty() {
                    push_text(
                        payload,
                        Some(format!("[diagnostics after this edit]\n{text}")),
                    );
                }
                if self.lsp_diagnostics {
                    self.watch_lsp(path);
                }
            }
        }
        for script in &self.after_chain {
            if self.aborted() {
                break;
            }
            run_legacy_hook(
                script,
                &json!({"phase": "after", "name": name, "isError": payload["result"]["isError"] == json!(true), "ms": payload["ms"]}),
            );
        }
    }

    fn watch_lsp(&self, path: &str) {
        if crate::lsp::server_for(path).is_none() {
            return;
        }
        let root = crate::jsstr::js_resolve(&self.cwd(), ".");
        let file = crate::jsstr::js_resolve(&root.to_string_lossy(), path)
            .to_string_lossy()
            .into_owned();
        let Ok(client) = crate::lsp::client_for(&file, &root.to_string_lossy()) else {
            return;
        };
        let before = client.latest_diagnostics(&file);
        if client.open(&file).is_err() {
            return;
        }
        let Some(sink) = self.on_diagnostics.clone() else {
            return;
        };
        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            while t0.elapsed() < std::time::Duration::from_secs(30) {
                std::thread::sleep(std::time::Duration::from_millis(100));
                let now = client.latest_diagnostics(&file);
                if now.is_some() && now != before {
                    let rel = real(std::path::Path::new(&file))
                        .strip_prefix(real(&root))
                        .map(|p| p.to_string_lossy().into_owned());
                    if let Ok(rel) = rel {
                        sink(json!({"file": rel, "problems": to_problems(now.as_ref().unwrap())}));
                    }
                    return;
                }
            }
        });
    }

    fn gate(&mut self, call: &Value) -> Option<Value> {
        let name = call["name"].as_str().unwrap_or("");
        let veto = |r: String| Some(json!({"block": true, "reason": r}));
        let (plan, mode) = {
            let p = self.perm.lock().unwrap();
            (
                p.plan,
                if self.sub_readonly == Some(true) {
                    "readonly".to_string()
                } else {
                    p.mode.clone()
                },
            )
        };
        if plan && self.writes(name, &call["input"]) {
            return veto("plan mode — research only; /plan off to execute".into());
        }
        if name == "task" {
            if !self.writes(name, &call["input"]) {
                return None;
            }
            if mode == "readonly" {
                return veto("read-only mode: only read-only sub-agents (explore)".into());
            }
            return None;
        }
        let refresh = self.perm.lock().unwrap().refresh.clone();
        if let Some(f) = refresh {
            f();
        }
        let (rules, mut dirs, ask) = {
            let p = self.perm.lock().unwrap();
            (p.parsed_rules(), p.extra_dirs.clone(), p.ask.clone())
        };
        dirs.push(
            crate::worktrees::worktree_root()
                .to_string_lossy()
                .into_owned(),
        );
        match decide(&mode, call, &self.cwd(), &rules, &dirs) {
            Decision::Allow => None,
            Decision::Deny(r) => veto(r),
            Decision::Ask(r) => {
                let Some(ask) = ask else {
                    return veto(format!(
                        "{r}; needs confirmation (rerun with --yes to allow)"
                    ));
                };
                let mut note = json!({"message": take_chars(&format!("tango needs your permission to use {name}: {r}"), 2000), "type": "permission_prompt"});
                self.emit("notification", &mut note);
                if ask(call, &r) {
                    None
                } else {
                    veto(format!("user declined ({r})"))
                }
            }
        }
    }
}

fn push_text(payload: &mut Value, text: Option<String>) {
    let Some(t) = text else { return };
    if !payload["result"]["content"].is_array() {
        payload["result"]["content"] = json!([]);
    }
    payload["result"]["content"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type": "text", "text": t}));
}

impl EventSink for HostBus {
    fn emit(&mut self, name: &str, payload: &mut Value) -> Option<Value> {
        let veto = self.host_listeners(name, payload);
        if veto.is_some() {
            return veto;
        }
        for l in self.listeners.iter_mut() {
            l(name, payload);
        }
        None
    }
}

impl HostBus {
    /// The host's own listeners, in TS registration order: lifecycle hooks, the gate, project
    /// diagnostics, legacy hook chains, checkpoints. The first veto wins.
    fn host_listeners(&mut self, name: &str, payload: &mut Value) -> Option<Value> {
        let sub = self.sub_readonly.is_some();
        match name {
            "before_tool" => {
                let call = payload["call"].clone();
                let tool = call["name"].as_str().unwrap_or("").to_string();
                if self.has("PreToolUse") {
                    let r = self.run(
                        "PreToolUse",
                        json!({"tool_name": tool, "tool_input": call["input"]}),
                        Some(&tool),
                    );
                    self.later(&r);
                    if let Some(s) = &r.stop {
                        self.stop(s);
                    }
                    if let Some(b) = r.block.as_ref().or(r.stop.as_ref()) {
                        return Some(
                            json!({"block": true, "reason": format!("PreToolUse hook: {b}")}),
                        );
                    }
                }
                // the interrupt landed in the hook above: the tool itself does not start
                if self.aborted() {
                    return Some(json!({"block": true, "reason": "aborted"}));
                }
                if let Some(v) = self.gate(&call) {
                    return Some(v);
                }
                for script in &self.before_chain {
                    if self.aborted() {
                        break;
                    }
                    run_legacy_hook(
                        script,
                        &json!({"phase": "before", "name": tool, "tool": tool, "input": call["input"]}),
                    );
                }
                if self.checkpoints
                    && self.cp_armed
                    && !self.aborted()
                    && self.writes(&tool, &call["input"])
                {
                    self.cp_armed = false;
                    self.cp_dirty = true;
                    self.snapshot(None);
                }
                None
            }
            "after_tool" => {
                self.after_tool(payload);
                None
            }
            "prompt_start" => {
                self.cp_armed = true;
                None
            }
            "prompt_end" => {
                self.cp_armed = false;
                if self.checkpoints && self.cp_dirty && !self.aborted() {
                    self.cp_dirty = false;
                    self.snapshot(Some("post"));
                }
                None
            }
            _ if sub => None,
            "before_prompt" => {
                if self.has("SessionStart") && !self.session_started {
                    self.session_started = true;
                    let r = self.run(
                        "SessionStart",
                        json!({"source": if self.resumed { "resume" } else { "startup" }}),
                        None,
                    );
                    Self::warn("SessionStart", &r.block);
                    self.later(&r);
                } else {
                    self.session_started = true;
                }
                if self.has("UserPromptSubmit") {
                    let r = self.run("UserPromptSubmit", json!({"prompt": payload["text"]}), None);
                    if let Some(b) = r.block.as_ref().or(r.stop.as_ref()) {
                        return Some(json!({"block": true, "reason": b}));
                    }
                    self.later(&r);
                }
                None
            }
            "error" if self.has("StopFailure") => {
                let msg = payload["error"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| payload["error"].to_string());
                let r = self.run(
                    "StopFailure",
                    json!({"error": take_chars(&msg, 20_000)}),
                    None,
                );
                Self::warn("StopFailure", &r.block);
                self.later(&r);
                None
            }
            "session_end" if self.has("SessionEnd") => {
                let reason = payload["reason"].as_str().unwrap_or("").to_string();
                let r = self.run("SessionEnd", json!({"reason": reason}), Some(&reason));
                Self::warn("SessionEnd", &r.block);
                None
            }
            "instructions_loaded" if self.has("InstructionsLoaded") => {
                let files = payload["files"].clone();
                let r = self.run("InstructionsLoaded", json!({"files_loaded": files.as_array().map(|a| a.len()).unwrap_or(0), "files": files}), None);
                Self::warn("InstructionsLoaded", &r.block);
                self.later(&r);
                if let Some(s) = &r.stop {
                    self.stop(s);
                }
                None
            }
            "cwd_changed" if self.has("CwdChanged") => {
                let r = self.run(
                    "CwdChanged",
                    json!({"old_cwd": payload["oldCwd"], "new_cwd": payload["newCwd"]}),
                    None,
                );
                Self::warn("CwdChanged", &r.block);
                self.later(&r);
                None
            }
            "notification" if self.has("Notification") => {
                let t = payload["type"].as_str().unwrap_or("").to_string();
                let r = self.run(
                    "Notification",
                    json!({"message": payload["message"], "notification_type": t}),
                    Some(&t),
                );
                Self::warn("Notification", &r.block);
                None
            }
            "subagent_start" | "task_created" => {
                let ev = if name == "subagent_start" {
                    "SubagentStart"
                } else {
                    "TaskCreated"
                };
                if !self.has(ev) {
                    return None;
                }
                let at = payload["agentType"].as_str().unwrap_or("").to_string();
                let r = self.run(ev, json!({"agent_type": at, "description": take_chars(payload["description"].as_str().unwrap_or(""), 20_000)}), Some(&at));
                self.later(&r);
                r.block
                    .or(r.stop)
                    .map(|b| json!({"block": true, "reason": b}))
            }
            "subagent_stop" | "task_completed" => {
                let ev = if name == "subagent_stop" {
                    "SubagentStop"
                } else {
                    "TaskCompleted"
                };
                if !self.has(ev) {
                    return None;
                }
                let at = payload["agentType"].as_str().unwrap_or("").to_string();
                let r = self.run(ev, json!({"agent_type": at, "description": take_chars(payload["description"].as_str().unwrap_or(""), 20_000), "task_id": payload["taskId"], "success": payload["success"], "status": payload["status"]}), Some(&at));
                Self::warn(ev, &r.block);
                self.later(&r);
                None
            }
            "before_stop" if self.has("Stop") => {
                let last = result_text(&payload["message"]);
                let r = self.run("Stop", json!({"stop_hook_active": payload["continued"], "last_assistant_message": take_chars(&last, 20_000)}), None);
                if let (Some(b), None) = (&r.block, &r.stop) {
                    return Some(json!({"block": true, "reason": b}));
                }
                self.later(&r);
                None
            }
            "before_compact" if self.has("PreCompact") => {
                let t = payload["trigger"].as_str().unwrap_or("").to_string();
                let r = self.run("PreCompact", json!({"trigger": t}), Some(&t));
                self.later(&r);
                if let Some(s) = &r.stop {
                    self.stop(s);
                }
                r.block.map(|b| json!({"block": true, "reason": b}))
            }
            "after_compact" if self.has("PostCompact") => {
                let t = payload["trigger"].as_str().unwrap_or("").to_string();
                let r = self.run("PostCompact", json!({"trigger": t, "summary": take_chars(payload["summary"].as_str().unwrap_or(""), 20_000)}), Some(&t));
                Self::warn("PostCompact", &r.block);
                self.later(&r);
                if let Some(s) = &r.stop {
                    self.stop(s);
                }
                None
            }
            _ => None,
        }
    }

    fn snapshot(&mut self, note: Option<&str>) {
        let sid = self.session_id();
        if self.aborted() {
            return;
        }
        if let Some(hash) = crate::git_snapshot::take_snapshot(
            &self.cwd(),
            &sid,
            20_000,
            512 * 1024 * 1024,
            self.abort.as_ref(),
        ) {
            let mut st = self.store.lock().unwrap();
            let mut e = json!({"kind": "checkpoint", "ts": crate::session::iso_of(std::time::SystemTime::now()), "hash": hash});
            if let Some(n) = note {
                e["note"] = json!(n);
            }
            let _ = st.append(e);
        }
    }
}

// ---------- sub-agents ----------

fn call_gist(input: &Value) -> String {
    let v = ["command", "path", "pattern", "query", "url"]
        .iter()
        .find_map(|k| input[*k].as_str())
        .unwrap_or("");
    crate::jsstr::take16(&crate::jsstr::collapse_ws(v), 120)
}

/// What an interrupted sub-agent had already: last words + newest tool results, capped.
pub fn partial_report(messages: &[Value], cap: usize) -> String {
    let (mut texts, mut results): (Vec<String>, Vec<String>) = (vec![], vec![]);
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    for m in messages {
        for b in m["content"].as_array().unwrap_or(&vec![]) {
            match b["type"].as_str().unwrap_or("") {
                "tool_call" => {
                    names.insert(
                        b["id"].as_str().unwrap_or("").into(),
                        crate::jsstr::trim(&format!(
                            "{} {}",
                            b["name"].as_str().unwrap_or(""),
                            call_gist(&b["input"])
                        ))
                        .to_string(),
                    );
                }
                "text" if m["role"] == "assistant" => {
                    let t = crate::jsstr::trim(b["text"].as_str().unwrap_or(""));
                    if !t.is_empty() {
                        texts.push(t.to_string());
                    }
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
                                        ""
                                    }
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let body = crate::jsstr::trim(&body.join("\n")).to_string();
                    if !body.is_empty() && body != "aborted" {
                        let n = names
                            .get(b["toolCallId"].as_str().unwrap_or(""))
                            .cloned()
                            .unwrap_or_else(|| "tool".into());
                        results.push(format!("[{n}]\n{body}"));
                    }
                }
                _ => {}
            }
        }
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(t) = texts.last() {
        parts.push(format!("last note: {t}"));
    }
    let mut room = cap as i64 - crate::jsstr::len16(&parts.join("\n\n")) as i64;
    for r in results.iter().rev() {
        if room <= 200 {
            break;
        }
        let n = crate::jsstr::len16(r) as i64;
        let piece = if n > room {
            format!(
                "{}\n…(truncated)",
                crate::jsstr::take16(r, (room - 20) as usize)
            )
        } else {
            r.clone()
        };
        room -= crate::jsstr::len16(&piece) as i64 + 2;
        parts.push(piece);
    }
    parts.join("\n\n")
}

pub fn sub_agent_prompt(def: &crate::task::SubAgentDef) -> String {
    let mut s = format!("\n\n# Sub-agent\nYou are the `{}` sub-agent. Another agent delegated ONE task to you; you do not see its conversation, only the task below. You cannot delegate further (there is no task tool). Work on your own: never ask the user anything (no ?choice, no ?suggest). End with a self-contained report for that agent: what you found or did, exact paths and line numbers, commands and their results, and anything you could not verify. ", def.name);
    if def.readonly {
        s.push_str("You are read-only: you can read, search and browse, but not edit files or run commands (no bash). If the task asks for a command, do the closest thing with your tools and say so in the report. ");
    }
    if let Some(i) = &def.instruction {
        s.push_str(&format!("\n\n{i}"));
    }
    s
}

/// What a sub-agent shares with its parent: permission state, cwd/model, tools, the frame sink.
pub struct SubCtx {
    pub cfg: Value,
    pub perm: Shared<PermState>,
    pub live: Shared<crate::agent::Live>,
    pub store: Shared<SessionStore>,
    pub inbox: Shared<Inbox>,
    pub mcp: Shared<Vec<McpTool>>,
    pub project_dir: Option<String>,
    /// task_progress / task_done payloads (the serve turns them into frames)
    pub emit: Arc<dyn Fn(&str, Value) + Send + Sync>,
    pub seq: std::sync::atomic::AtomicU64,
    pub running: std::sync::atomic::AtomicUsize,
}

pub const MAX_BG_TASKS: usize = 4;

fn run_sub(
    ctx: &Arc<SubCtx>,
    def: &crate::task::SubAgentDef,
    input: &Value,
    abort: Arc<AtomicBool>,
    id: &str,
    background: bool,
) -> (String, bool, String, Value) {
    let (pcwd, pmodel, psuffix, skipped) = {
        let l = ctx.live.lock().unwrap();
        (
            l.cwd.clone(),
            l.model.clone(),
            l.system_suffix.clone(),
            l.skipped.clone(),
        )
    };
    let models = crate::config::load_models();
    let cfg = crate::project_config::resolve_config(&pcwd).0;
    let groups = cfg["groups"].clone();
    let raw = if let Some(m) = &def.model {
        json!(m)
    } else {
        cfg["roles"]["subagent"].clone()
    };
    let chain = crate::config::model_chain(&raw, &models, &groups)
        .unwrap_or_else(|_| vec![pmodel.clone()]);
    let skipped_ids = skipped.lock().unwrap().clone();
    let model = chain
        .iter()
        .find(|m| {
            m["id"]
                .as_str()
                .map(|id| !skipped_ids.iter().any(|s| s == id))
                .unwrap_or(false)
        })
        .cloned()
        .or_else(|| chain.first().cloned())
        .unwrap_or(pmodel);
    let desc = input["description"].as_str().unwrap_or("").to_string();
    let label = crate::jsstr::take16(&format!("task:{} {desc}", def.name), 80);
    let (pid, branch) = {
        let st = ctx.store.lock().unwrap();
        (
            st.id.clone(),
            st.meta()
                .and_then(|m| m["branch"].as_str().map(String::from)),
        )
    };
    let sub_store = match SessionStore::create(
        &crate::paths::tango_dir().join("sessions"),
        &pcwd,
        Some(&label),
        None,
        branch.as_deref(),
        Some(&pid),
    ) {
        Ok(s) => Arc::new(std::sync::Mutex::new(s)),
        Err(e) => {
            return (
                format!("sub-agent failed: {e}"),
                false,
                String::new(),
                Value::Null,
            )
        }
    };
    let sid = sub_store.lock().unwrap().id.clone();
    // Which model this sub-agent actually ran on, in its own session record. Without it there is
    // no way to answer, after the fact, whether a handoff really moved up the ladder or silently
    // stayed on `roles.subagent` — the whole point of a definition that names a model.
    if let Some(mid) = model["id"].as_str().filter(|s| !s.is_empty()) {
        let _ = sub_store.lock().unwrap().set_model(mid);
    }
    let tools = Toolset {
        mcp: if def.readonly {
            Arc::new(std::sync::Mutex::new(vec![]))
        } else {
            ctx.mcp.clone()
        },
        sub_agents: vec![],
        task: None,
        readonly: def.readonly,
    };
    let inbox: Shared<Inbox> = Default::default();
    let live = Arc::new(std::sync::Mutex::new(crate::agent::Live {
        model: model.clone(),
        cwd: pcwd.clone(),
        effort: None,
        system_suffix: Some(sub_agent_prompt(def) + psuffix.as_deref().unwrap_or("")),
        compact_at: 0.75,
        total_cost_usd: 0.0,
        flow: false,
        discuss: false,
        discuss_before: None,
        discuss_route: None,
        chain,
        group: None,
        skipped,
    }));
    let mut bus = HostBus::new(
        &ctx.cfg,
        ctx.perm.clone(),
        live.clone(),
        inbox.clone(),
        sub_store.clone(),
        ctx.project_dir.clone(),
        Some(def.readonly),
    );
    bus.abort = Some(abort.clone());
    if !background {
        let (emit, name) = (ctx.emit.clone(), def.name.clone());
        let mut step = 0u64;
        bus.listeners.push(Box::new(move |ev: &str, p: &mut Value| {
            if ev == "before_tool" {
                step += 1;
                emit("task_progress", json!({"agent": name, "step": step, "tool": p["call"]["name"], "detail": call_gist(&p["call"]["input"])}));
            } else if ev == "model_switch" {
                let from = p["from"].as_str().unwrap_or("");
                let to = p["to"].as_str().unwrap_or("");
                emit("task_progress", json!({"agent": name, "step": step, "tool": "model", "detail": format!("{from} → {to}")}));
            }
        }));
    }
    let mut agent = Agent::new(
        sub_store.clone(),
        HttpModel,
        tools,
        bus,
        crate::agent::LiveContext,
        model,
        &pcwd,
    );
    agent.live = live;
    agent.inbox = inbox;
    // The same flag the parent uses. The bus already has it, so the next tool is refused,
    // but the model call only watches Agent::abort. Without this, Ctrl+C during a review
    // blocks the next tool and then waits out the thinking that is already in flight.
    agent.abort = abort.clone();
    let r = agent.prompt(
        input["prompt"].as_str().unwrap_or(""),
        vec![],
        None,
        &mut |_| {},
    );
    let (text, ok) = match r {
        Ok(msg) => {
            let text = crate::jsstr::trim(
                &msg["content"]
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
                            .collect::<String>()
                    })
                    .unwrap_or_default(),
            )
            .to_string();
            let ok = msg["stopReason"] != "aborted" && msg["stopReason"] != "error"
                && (def.name != "reasoner" || (!text.is_empty() && msg["stopReason"] == "stop"));
            if !ok && text.is_empty() {
                let partial = partial_report(&sub_store.lock().unwrap().all_messages(), 8000);
                (
                    if partial.is_empty() {
                        "aborted".to_string()
                    } else {
                        format!("interrupted before its report; work so far:\n\n{partial}")
                    },
                    ok,
                )
            } else {
                (text, ok)
            }
        }
        Err(e) => (format!("sub-agent failed: {}", e.message()), false),
    };
    let cost = agent.total_cost_usd();
    ctx.live.lock().unwrap().total_cost_usd += cost;
    // Include turns before compaction as well. Only numerical usage leaves the child.
    let mut usage = json!({"input":0,"output":0,"cacheRead":0,"cacheWrite":0});
    for e in sub_store.lock().unwrap().entries() {
        if e["kind"] == "message" && e["message"]["role"] == "assistant" {
            for key in ["input", "output", "cacheRead", "cacheWrite"] {
                let tokens = e["message"]["usage"][key].as_u64().unwrap_or(0);
                usage[key] = json!(usage[key].as_u64().unwrap_or(0) + tokens);
            }
        }
    }
    let done = json!({"id": id, "agent": def.name, "description": desc, "ok": ok, "sessionId": sid, "costUsd": cost, "usage": usage, "background": background});
    (text, ok, sid, done)
}

/// The parent's `task` runner: foreground runs inline; `__background` starts a thread whose report
/// is delivered to the parent's inbox.
pub fn task_runner(ctx: Arc<SubCtx>) -> TaskRunner {
    Arc::new(
        move |def: &crate::task::SubAgentDef,
              input: &Value,
              _call: &str,
              abort: &Arc<AtomicBool>| {
            use std::sync::atomic::Ordering::SeqCst;
            if input["__background"] == json!(true) {
                if ctx.running.load(SeqCst) >= MAX_BG_TASKS {
                    return json!({"error": format!("{MAX_BG_TASKS} background tasks already running; wait for one to report")});
                }
                let id = format!("t{}", ctx.seq.fetch_add(1, SeqCst) + 1);
                ctx.running.fetch_add(1, SeqCst);
                let (c, d, i, tid) = (ctx.clone(), def.clone(), input.clone(), id.clone());
                std::thread::spawn(move || {
                    let (text, ok, sid, done) =
                        run_sub(&c, &d, &i, Arc::new(AtomicBool::new(false)), &tid, true);
                    let note = format!(
                        "（后台任务 {tid} · {}：{} {} · session {}）\n{text}",
                        d.name,
                        i["description"].as_str().unwrap_or(""),
                        if ok { "完成" } else { "失败" },
                        crate::session::short_id(&sid)
                    );
                    let busy = {
                        let mut ib = c.inbox.lock().unwrap();
                        if ib.is_busy() {
                            ib.push_raw(&note);
                            true
                        } else {
                            false
                        }
                    };
                    if !busy {
                        let _ = c.store.lock().unwrap().append_message(
                            json!({"role":"user","content":[{"type":"text","text":note}]}),
                            None,
                        );
                    }
                    (c.emit)("task_done", done);
                    c.running.fetch_sub(1, SeqCst);
                });
                return json!({"id": id});
            }
            let id = format!("t{}", ctx.seq.fetch_add(1, SeqCst) + 1);
            let (text, ok, sid, done) = run_sub(&ctx, def, input, abort.clone(), &id, false);
            (ctx.emit)("task_done", done);
            json!({"text": text, "ok": ok, "sessionId": sid})
        },
    )
}

/// A bus both lanes can reach: the agent emits through it; the immediate lane (e.g. /cd) too.
#[derive(Clone)]
pub struct SharedBus(pub Arc<std::sync::Mutex<HostBus>>);
impl EventSink for SharedBus {
    fn emit(&mut self, name: &str, payload: &mut Value) -> Option<Value> {
        self.0.lock().unwrap().emit(name, payload)
    }
}
