//! Assembly of a live agent (src/host.ts): the HTTP model transport, the tool set (built-ins,
//! MCP bridges, `task`), and the event bus with its listeners — lifecycle hooks, the permission
//! gate, checkpoints, project diagnostics — plus whatever the serve adds (frames out).
use crate::agent::{
    Agent, EventSink, Inbox, ModelError, ModelStream, Shared, ToolExec,
};
use crate::background::BgWorkItem;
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
        let mut command = std::process::Command::new(&sh.file);
        command
            .args(&sh.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .envs(crate::env_file::child_env(&extra));
        // A hook script is arbitrary user code: keep it off the terminal like every other child.
        crate::shell::detach_from_terminal(&mut command);
        let child = command.spawn();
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

/// Runs a `task` sub-agent: (def, input, callId, abort, parent deadline) → tool result.
/// A foreground child must give up when the parent's turn deadline passes; background tasks
/// get `None` because they are detached from the turn.
pub type TaskRunner = Arc<
    dyn Fn(
            &crate::task::SubAgentDef,
            &Value,
            &str,
            &Arc<AtomicBool>,
            Option<std::time::Instant>,
        ) -> Value
        + Send
        + Sync,
>;

/// Asks the person for a secret value in a masked prompt: (variable name, one-line prompt) →
/// the typed value, or None when cancelled / no interactive client answered. The caller writes
/// it to ~/.tango/env; the value is never put in a tool result or the transcript.
pub type SecretAskFn = Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

pub struct Toolset {
    pub mcp: Shared<Vec<McpTool>>,
    pub sub_agents: Vec<Value>,
    /// None: a sub-agent's set (no task, maybe read-only)
    pub task: Option<TaskRunner>,
    /// None: no interactive client attached (one-shot CLI, sub-agents): `ask_secret` is not offered
    pub ask_secret: Option<SecretAskFn>,
    pub readonly: bool,
    /// Per-agent extra environment for child processes (bash foreground/background), layered
    /// over the env files by `child_env_at`. Empty for ordinary agents; a scheduled task run
    /// carries its task name and actual session ID here so nothing touches the process env.
    pub child_env: BTreeMap<String, String>,
}

impl Toolset {
    fn builtin_allowed(&self, name: &str) -> bool {
        if name == "ask_secret" && self.ask_secret.is_none() {
            return false;
        }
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
                    "background":{"type":"boolean","description":"Run without waiting (any agent except reasoner, which always returns its report inline). The report arrives later as a message; writable background agents share this workspace, so avoid overlapping edits."}
                },"required":["description","prompt"]}
            }));
        }
        if !self.readonly {
            out.extend(
                self.mcp
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .iter()
                    .map(|t| t.schema.clone()),
            );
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
        self.execute_call("", name, input, cwd, session_id, abort, deadline)
    }
    fn execute_call(
        &mut self,
        call_id: &str,
        name: &str,
        input: &Value,
        cwd: &str,
        session_id: &str,
        abort: &Arc<AtomicBool>,
        deadline: Option<std::time::Instant>,
    ) -> Result<Value, String> {
        if name == "ask_secret" {
            let var = input["name"].as_str().unwrap_or("").trim();
            if !crate::env_file::is_valid_env_name(var) {
                return Ok(crate::tools::error(format!(
                    "ask_secret: \"{var}\" is not a valid variable name (use letters, digits and _, e.g. LOCAL_192_168_1_20_11434_API_KEY)"
                )));
            }
            let Some(ask) = &self.ask_secret else {
                return Ok(crate::tools::error(
                    "ask_secret: no interactive prompt is available here — ask the user to run /secret <VAR> or add the line to ~/.tango/env".to_string(),
                ));
            };
            let prompt = input["prompt"].as_str().unwrap_or("");
            return match ask(var, prompt) {
                None => Ok(crate::tools::error(format!(
                    "ask_secret: the user cancelled the prompt; {var} was not saved"
                ))),
                Some(v) if v.trim().is_empty() => Ok(crate::tools::error(format!(
                    "ask_secret: empty value; {var} was not saved"
                ))),
                Some(v) => match crate::env_file::set_env_var(var, v.trim()) {
                    Ok(path) => Ok(json!({"content":[{"type":"text","text":format!(
                        "Saved {var} to {} (value hidden). Retry using the variable {var}; never ask for or print the value.",
                        path.display()
                    )}]})),
                    Err(e) => Ok(crate::tools::error(format!("ask_secret: {e}"))),
                },
            };
        }
        if name == "task" {
            if let Some(run) = &self.task {
                return Ok(run_task(run, &self.sub_agents, input, call_id, abort, deadline));
            }
        }
        // External I/O tools may block in network/protocol waits (30s web, 10s MCP, up to
        // 60s LSP initialize, warm-retry loops). Run them behind the same turn deadline and
        // interrupt flag so one slow backend cannot hold the whole turn past its budget.
        if matches!(name, "web_search" | "web_fetch" | "lsp") {
            let (name2, input2, cwd2, sid2, abort2) = (
                name.to_string(),
                input.clone(),
                cwd.to_string(),
                session_id.to_string(),
                abort.clone(),
            );
            let out = run_bounded_tool(name, abort, deadline, move || {
                crate::toolbox::execute(&name2, &input2, &cwd2, &sid2, Some(&abort2), None)
            });
            return Ok(match out {
                Ok(Some(v)) => v,
                Ok(None) => return Err(format!("unknown tool: {name}")),
                Err(e) => crate::tools::error(e),
            });
        }
        if let Some(r) = crate::toolbox::execute_with_env(
            name,
            input,
            cwd,
            session_id,
            Some(abort),
            deadline,
            &self.child_env,
        ) {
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
                let args = if input.is_object() {
                    input.clone()
                } else {
                    json!({})
                };
                let out = run_bounded_tool(name, abort, deadline, move || {
                    server.call_tool(&remote, args)
                });
                Ok(match out {
                    Ok(r) => json!({
                        "content":[{"type":"text","text":r["text"]}],
                        "isError": r["isError"]
                    }),
                    Err(e) => crate::tools::error(e),
                })
            }
            None => Err(format!("unknown tool: {name}")),
        }
    }
}

/// Run a synchronous external-I/O tool on a helper thread while the caller watches the turn's
/// deadline and interrupt flag every 25 ms. The helper's own transport timeout remains the
/// backstop; this wrapper guarantees the model turn stops waiting at the budget even when that
/// library timeout is late, ignores cancellation, or a protocol does several requests in a row.
/// A late worker result is dropped — the tool error tells the model the action was abandoned.
fn run_bounded_tool<T: Send + 'static>(
    name: &str,
    abort: &Arc<AtomicBool>,
    deadline: Option<std::time::Instant>,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    use std::sync::atomic::Ordering::Relaxed;
    let expired = || deadline.is_some_and(|d| std::time::Instant::now() >= d);
    if abort.load(Relaxed) {
        return Err(format!("{name}: interrupted"));
    }
    if expired() {
        return Err(format!(
            "{name}: this turn's time budget ran out before the tool started"
        ));
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    loop {
        if abort.load(Relaxed) {
            return Err(format!("{name}: interrupted"));
        }
        if expired() {
            return Err(format!(
                "{name}: this turn's time budget ran out while waiting for the tool; its late result is ignored"
            ));
        }
        let slice = match deadline {
            Some(d) => d
                .saturating_duration_since(std::time::Instant::now())
                .min(std::time::Duration::from_millis(25)),
            None => std::time::Duration::from_millis(25),
        };
        if slice.is_zero() {
            continue;
        }
        match rx.recv_timeout(slice) {
            Ok(v) => return Ok(v),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(format!("{name}: tool worker ended without a result"))
            }
        }
    }
}

struct RunnerDeps<'a> {
    run: &'a TaskRunner,
    subs: &'a [Value],
    call_id: &'a str,
    abort: &'a Arc<AtomicBool>,
    deadline: Option<std::time::Instant>,
}
impl crate::task::TaskDeps for RunnerDeps<'_> {
    fn sub_agents(&self) -> Vec<Value> {
        self.subs.to_vec()
    }
    fn run(&self, def: &crate::task::SubAgentDef, input: &Value) -> crate::task::TaskRunResult {
        // Only start() can set the internal thread flag. Tool input is not trusted.
        let mut foreground = input.clone();
        foreground["__background"] = json!(false);
        let r = (self.run)(def, &foreground, self.call_id, self.abort, self.deadline);
        crate::task::TaskRunResult {
            text: r["text"].as_str().unwrap_or("").to_string(),
            session_id: r["sessionId"].as_str().unwrap_or("").to_string(),
            ok: r["ok"] == json!(true),
            model: r["model"].as_str().unwrap_or("").to_string(),
        }
    }
    fn start(&self, def: &crate::task::SubAgentDef, input: &Value) -> Result<String, String> {
        let mut i = input.clone();
        i["__background"] = json!(true);
        let r = (self.run)(def, &i, self.call_id, self.abort, None);
        match r["error"].as_str() {
            Some(e) => Err(e.to_string()),
            None => Ok(r["id"].as_str().unwrap_or("").to_string()),
        }
    }
}

fn run_task(
    run: &TaskRunner,
    subs: &[Value],
    input: &Value,
    call_id: &str,
    abort: &Arc<AtomicBool>,
    deadline: Option<std::time::Instant>,
) -> Value {
    crate::task::execute(&RunnerDeps { run, subs, call_id, abort, deadline }, input)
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

/// Long log text is redacted before it leaves the host; the TUI owns the visible 10-line window.
fn task_log_step(p: &Value) -> (String, String) {
    let call = &p["call"];
    let tool = call["name"].as_str().unwrap_or("?").to_string();
    let input = &call["input"];
    let text = ["command", "path", "url", "query", "pattern"]
        .iter()
        .find_map(|k| input[*k].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| crate::tool_brief::call_summary(input).text);
    (tool, text)
}

/// A tool result's public text: text blocks joined per line (images and structured
/// payloads are left out).
fn task_log_result(result: &Value) -> Option<String> {
    let blocks = result["content"].as_array()?;
    let text = blocks
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// A child message's public text: `type: "text"` blocks only — private reasoning
/// (`thinking`/`reasoning`), tool_use and tool results are never logged.
fn task_log_message(msg: &Value) -> Option<String> {
    if msg["role"] != "assistant" {
        return None;
    }
    let blocks = msg["content"].as_array()?;
    let text = blocks
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// A log string with the known secrets replaced before it reaches a client.
fn redact_log(text: &str, secrets: &[crate::redact::Secret]) -> String {
    crate::redact::redact_text(text, secrets)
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
        let resumed = store.lock().unwrap_or_else(|p| p.into_inner()).message_count() > 0;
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
        self.live.lock().unwrap_or_else(|p| p.into_inner()).cwd.clone()
    }
    fn session_id(&self) -> String {
        self.store.lock().unwrap_or_else(|p| p.into_inner()).id.clone()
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
            let p = self.perm.lock().unwrap_or_else(|p| p.into_inner());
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
        let refresh = self.perm.lock().unwrap_or_else(|p| p.into_inner()).refresh.clone();
        if let Some(f) = refresh {
            f();
        }
        let (rules, mut dirs, ask) = {
            let p = self.perm.lock().unwrap_or_else(|p| p.into_inner());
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
            let mut st = self.store.lock().unwrap_or_else(|p| p.into_inner());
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
    /// The resolved model→tool round cap shared with every sub-agent worker (parent's
    /// `--max-tool-rounds` / `maxTurns`, validated to 1-500; default 64).
    pub max_turns: u32,
    /// Live `task` workers by uid (`worker:<parent session>:<worker id>`): inserted Running when a
    /// worker starts and updated to its final status (with `ended_at`) on every return path. The
    /// serve's Background Center overlays this book on persisted worker sessions; nothing removes
    /// an entry, so a finished worker still shows its last status.
    pub workers: Shared<BTreeMap<String, BgWorkItem>>,
    /// Scheduled-task identity shared by every child agent in the run: forwarded to the
    /// sub-agent's Toolset so its bash children carry the same env as the parent's.
    pub child_env: BTreeMap<String, String>,
}

pub use crate::background::merge_workers;

/// Resolve the model→tool round cap the same way the parent CLI/serve agent does:
/// `--max-tool-rounds` wins over `maxTurns`, accepted only as a number in 1-500 (floor),
/// otherwise the Agent::new default 64.
pub fn resolve_max_turns(max_tool_rounds: Option<u32>, cfg: &Value) -> u32 {
    let max_turns = max_tool_rounds
        .map(|n| n as f64)
        .or_else(|| cfg["maxTurns"].as_f64());
    max_turns
        .filter(|n| (1.0..=500.0).contains(n))
        .map(|n| n.floor() as u32)
        .unwrap_or(64)
}

pub const MAX_BG_TASKS: usize = 4;

/// A foreground `reasoner` may not hold the parent turn forever: a wedged model connection gets
/// cancelled after this long and the parent receives a tool error. 120s unless the config says
/// otherwise. `reasonerTimeoutSeconds` is a positive number; anything else falls back to the
/// default. It bounds the wait on the foreground lane only — a late finisher is never charged
/// and never delivered.
pub const REASONER_TIMEOUT_SECS: f64 = 120.0;
pub const SUBAGENT_TIMEOUT_SECS: f64 = 1800.0;

/// `reasonerTimeoutSeconds` from the merged project config: a positive number wins, everything
/// else (missing, zero, negative, non-numeric) falls back to `REASONER_TIMEOUT_SECS`.
pub fn reasoner_timeout_secs(cfg: &Value) -> f64 {
    match cfg["reasonerTimeoutSeconds"].as_f64() {
        Some(s) if s > 0.0 => s,
        _ => REASONER_TIMEOUT_SECS,
    }
}

/// How long a foreground sub-agent other than `reasoner` may hold the parent turn without
/// reporting, before it is cancelled and the parent gets a tool error. Default 30 minutes;
/// an active parent turn's `waitGuard` deadline can shorten it further.
pub fn subagent_timeout_secs(cfg: &Value) -> f64 {
    match cfg["subagentTimeoutSeconds"].as_f64() {
        Some(s) if s > 0.0 => s,
        _ => SUBAGENT_TIMEOUT_SECS,
    }
}

/// The effective foreground wait budget: the configured task timeout, shortened by the parent
/// turn's deadline. Returns `(budget, cut_by_parent_deadline)`.
fn foreground_wait_budget(
    deadline: Option<std::time::Instant>,
    now: std::time::Instant,
    timeout_secs: f64,
) -> (std::time::Duration, bool) {
    let limit = std::time::Duration::from_secs_f64(timeout_secs.min(1e9));
    match deadline {
        Some(d) => {
            let left = d.saturating_duration_since(now);
            if left <= limit {
                (left, true)
            } else {
                (limit, false)
            }
        }
        None => (limit, false),
    }
}

/// Snapshot a child's accounting from outside: take the usage and cost the child has reached so
/// far. `costUsd` in the snapshot is already priced with the child's model rates. The snapshot
/// only ever grows (the child's own turn listener keeps adding to it), so a waiter that timed
/// out sees at least everything a turn had charged; amounts the child has not reached yet are
/// never invented.
fn freeze_child_accounting(
    child_usage: &Shared<Value>,
    agent: &str,
    id: &str,
    input: &Value,
    ok: bool,
    timeout: bool,
) -> Value {
    let st = child_usage.lock().unwrap_or_else(|p| p.into_inner());
    let (usage, cost) = (st["usage"].clone(), st["costUsd"].clone());
    json!({
        "id": id, "agent": agent,
        "description": input["description"].as_str().unwrap_or(""),
        "ok": ok, "sessionId": Value::Null, "costUsd": cost,
        "usage": usage, "background": false, "timeout": timeout
    })
}

/// The child's single accounting moment: charge the record into the parent's live totals and
/// emit its one `task_done`. Every lane in `task_runner` ends here — exactly once per child:
/// the foreground wait on normal completion, timeout, abort or panic, and the background
/// thread when its child finishes. `run_sub` never charges by itself.
fn finish_child(ctx: &SubCtx, done: &Value) {
    ctx.live
        .lock()
        .unwrap()
        .total_cost_usd += done["costUsd"].as_f64().unwrap_or(0.0);
    (ctx.emit)("task_done", done.clone());
}

/// The book takes the worker Running and the `background` started frame goes out with it —
/// one started per live worker; the finished counterpart is [`WorkerMark`]'s drop. The frame
/// is emitted after the insert, so a reader of the book never misses the worker.
fn worker_started(
    workers: &Shared<BTreeMap<String, BgWorkItem>>,
    emit: &Arc<dyn Fn(&str, Value) + Send + Sync>,
    item: BgWorkItem,
) {
    workers
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(item.uid.clone(), item.clone());
    emit(
        "background",
        crate::background::background_frame("started", &item),
    );
}

/// Owns one live worker's entry in the shared book (`SubCtx::workers`): whatever way `run_sub`
/// returns, the entry gets its final status (`Done` when the child reported success, `Failed`
/// otherwise) and an `ended_at`. The caller reports success through [`WorkerMark::finish`].
/// The drop also fires the worker's one `background` finished frame — after the book is
/// updated, outside its lock.
struct WorkerMark {
    workers: Shared<BTreeMap<String, BgWorkItem>>,
    uid: String,
    ok: bool,
    emit: Arc<dyn Fn(&str, Value) + Send + Sync>,
}

impl WorkerMark {
    fn finish(mut self, ok: bool) {
        self.ok = ok;
    }
}

impl Drop for WorkerMark {
    fn drop(&mut self) {
        let status = if self.ok {
            crate::background::BgStatus::Done
        } else {
            crate::background::BgStatus::Failed
        };
        let now = crate::session::iso_of(std::time::SystemTime::now());
        // Poison-safe: a panic elsewhere must not leave the worker stuck Running.
        let final_row = if let Some(w) = self.workers.lock().unwrap_or_else(|p| p.into_inner()).get_mut(&self.uid) {
            w.status = status;
            w.ended_at = Some(now);
            Some(w.clone())
        } else {
            None
        };
        if let Some(item) = final_row {
            (self.emit)(
                "background",
                crate::background::background_frame("finished", &item),
            );
        }
    }
}

/// Runs a sub-agent to completion. It never emits `task_done` itself: it only keeps the shared
/// usage snapshot current and returns its result. The single accounting moment belongs to
/// whoever waits for the child — the foreground wait in `task_runner` (normal completion,
/// timeout, abort or panic) or, for a background task, the child thread when its wait was
/// abandoned. This removes the race a child-side check had: a freeze racing the child's own
/// check could let both parties charge, or neither.
#[allow(clippy::too_many_arguments)]
fn run_sub(
    ctx: &Arc<SubCtx>,
    def: &crate::task::SubAgentDef,
    input: &Value,
    call_id: &str,
    abort: Arc<AtomicBool>,
    id: &str,
    background: bool,
    // Usage snapshot of the child's own turns, owned by the caller and kept current by a bus
    // listener; the timeout lane reads it to freeze the known amount.
    child_usage: &Shared<Value>,
) -> (String, bool, String, Value) {
    let (pcwd, pmodel, psuffix, skipped) = {
        let l = ctx.live.lock().unwrap_or_else(|p| p.into_inner());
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
    let skipped_ids = skipped.lock().unwrap_or_else(|p| p.into_inner()).clone();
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
        let st = ctx.store.lock().unwrap_or_else(|p| p.into_inner());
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
    let sid = sub_store.lock().unwrap_or_else(|p| p.into_inner()).id.clone();
    // Which model this sub-agent actually ran on, in its own session record. Without it there is
    // no way to answer, after the fact, whether a handoff really moved up the ladder or silently
    // stayed on `roles.subagent` — the whole point of a definition that names a model.
    if let Some(mid) = model["id"].as_str().filter(|s| !s.is_empty()) {
        let _ = sub_store
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .set_model(mid);
    }
    // The worker is live from this point until this function returns, by whatever path: the
    // shared book holds it Running under `worker:<parent>:<sid>`, and the guard writes its final
    // status back (`Done` when the child reported `ok`, `Failed` otherwise) with an end time.
    // Placed after the session exists, so a store that never opened records no worker.
    let worker_uid = format!("worker:{pid}:{sid}");
    let log_file = sub_store.lock().unwrap_or_else(|p| p.into_inner()).file();
    let _worker = WorkerMark {
        workers: ctx.workers.clone(),
        uid: worker_uid.clone(),
        ok: false,
        emit: ctx.emit.clone(),
    };
    let worker_item = crate::background::BgWorkItem {
        resource_kind: "job".into(),
        uid: worker_uid,
        id: sid.clone(),
        kind: crate::background::BgKind::Task,
        title: crate::jsstr::take16(&format!("task:{} {desc}", def.name), 80),
        cwd: pcwd.clone(),
        status: crate::background::BgStatus::Running,
        started_at: crate::session::iso_of(std::time::SystemTime::now()),
        ended_at: None,
        pid: None,
        session_id: Some(sid.clone()),
        worktree: None,
        log_file: Some(log_file.to_string_lossy().to_string()),
        unread: false,
        on_complete: crate::background::OnComplete::Notify,
    };
    worker_started(&ctx.workers, &ctx.emit, worker_item);
    // What the child really runs on is user-visible feedback from the first moment it is known:
    // a resolved provider/model id (`model["id"]`, after the chain picked the first usable
    // entry), never the group name it was picked from. `task_progress` with `tool: "start"` is
    // that moment; serve turns it into a frame, the clients show the id on the task line.
    let model_id = model["id"].as_str().unwrap_or("").to_string();
    if !model_id.is_empty() {
        (ctx.emit)(
            "task_progress",
            json!({"agent": def.name, "id": id, "taskId": id, "callId": call_id, "step": 0, "tool": "start", "kind": "start", "detail": "", "model": model_id.clone(), "background": background, "sessionId": sid.clone()}),
        );
    }
    let tools = Toolset {
        mcp: if def.readonly {
            Arc::new(std::sync::Mutex::new(vec![]))
        } else {
            ctx.mcp.clone()
        },
        sub_agents: vec![],
        task: None,
        ask_secret: None,
        readonly: def.readonly,
        child_env: ctx.child_env.clone(),
    };
    let inbox: Shared<Inbox> = Default::default();
    let live = Arc::new(std::sync::Mutex::new(crate::agent::Live {
        model: model.clone(),
        cwd: pcwd.clone(),
        effort: None,
        system_suffix: Some(sub_agent_prompt(def) + psuffix.as_deref().unwrap_or("")),
        compact_at: 0.75,
        total_cost_usd: 0.0,
        turn_cost_usd: 0.0,
        budget: Default::default(),
        budget_warned: false,
        budget_ignored: false,
        per_call_warned: false,
        cheap_hint_said: false,
        merge_hint_said: false,
        handoff_nudged: false,
        flow: Default::default(),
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
    // Running-usage snapshot of this child: every assistant `turn_end` adds to `usage` while the
    // child runs, so whoever stops waiting (the reasoner timeout) can charge exactly what is
    // known — no invented amounts. `costUsd` is the agent's own per-turn figure (`p.costUsd`),
    // already priced with the child's model rates. The caller owns the snapshot; this only fills
    // it.
    {
        let snap = child_usage.clone();
        bus.listeners.push(Box::new(move |ev: &str, p: &mut Value| {
            if ev == "turn_end" {
                let mut st = snap.lock().unwrap_or_else(|p| p.into_inner());
                let mut u = st["usage"].clone();
                for key in ["input", "output", "cacheRead", "cacheWrite"] {
                    u[key] = json!(u[key].as_u64().unwrap_or(0) + p["usage"][key].as_u64().unwrap_or(0));
                }
                st["usage"] = u;
                st["costUsd"] = json!(p["costUsd"].as_f64().unwrap_or(0.0));
            }
        }));
    }
    {
        let (emit, name) = (ctx.emit.clone(), def.name.clone());
        let bg = background;
        let session = sid.clone();
        let mut step = 0u64;
        let current_model = Arc::new(Mutex::new(model_id.clone()));
        // the run's stable ids: clients file the inline log under `taskId` and bind it to the
        // parent's ⚙ row by `callId`, so concurrent tasks of one agent keep separate logs.
        // Background runs carry `background: true` and their own `sessionId`: clients route
        // their progress to the Background Center instead of a foreground tool-call row.
        let task_key = id.to_string();
        let call_key = call_id.to_string();
        // known secrets are fixed for the run; every log string goes through them before it
        // leaves the host (the tool result was already redacted by the agent)
        let secrets = crate::redact::known_secrets();
        bus.listeners.push(Box::new(move |ev: &str, p: &mut Value| match ev {
            "before_tool" => {
                step += 1;
                let (tool, full) = task_log_step(p);
                let model = current_model.lock().unwrap_or_else(|p| p.into_inner()).clone();
                emit("task_progress", json!({
                    "agent": name, "taskId": task_key, "callId": call_key, "step": step, "kind": "step",
                    "tool": tool, "detail": redact_log(&call_gist(&p["call"]["input"]), &secrets),
                    "model": model, "log": redact_log(&full, &secrets),
                    "background": bg, "sessionId": session
                }));
            }
            "after_tool" => {
                if let Some(text) = task_log_result(&p["result"]) {
                    let model = current_model.lock().unwrap_or_else(|p| p.into_inner()).clone();
                    emit("task_progress", json!({
                        "agent": name, "taskId": task_key, "callId": call_key, "step": step, "kind": "output",
                        "tool": p["call"]["name"], "detail": "", "model": model,
                        "log": redact_log(&text, &secrets),
                        "background": bg, "sessionId": session
                    }));
                }
            }
            // the child's public words: text blocks only, never its private reasoning
            "message" => {
                if let Some(text) = task_log_message(&p["message"]) {
                    let model = current_model.lock().unwrap_or_else(|p| p.into_inner()).clone();
                    emit("task_progress", json!({
                        "agent": name, "taskId": task_key, "callId": call_key, "step": step, "kind": "text",
                        "tool": "text", "detail": "", "model": model,
                        "log": redact_log(&text, &secrets),
                        "background": bg, "sessionId": session
                    }));
                }
            }
            "model_switch" => {
                let from = p["from"].as_str().unwrap_or("");
                let to = p["to"].as_str().unwrap_or("");
                // the failover's new model is the one to show from now on, not the one we started on
                *current_model.lock().unwrap_or_else(|p| p.into_inner()) = to.to_string();
                emit("task_progress", json!({
                    "agent": name, "taskId": task_key, "callId": call_key, "step": step, "kind": "model",
                    "tool": "model", "detail": format!("{from} → {to}"), "model": to,
                    "background": bg, "sessionId": session
                }));
            }
            // A stuck/slow child model request produces retry/error frames only in the child's
            // own bus. Forward the retry line to the parent as a task_progress update so the
            // live "⚙ task …" row (or a background task's stage line) changes from spinner to an
            // explicit stalled/retrying state instead of looking busy for hours.
            "retry" => {
                let reason = p["reason"].as_str().unwrap_or("?");
                let attempt = p["attempt"].as_u64().unwrap_or(0);
                let max = p["max"].as_u64().unwrap_or(0);
                let model = current_model.lock().unwrap_or_else(|p| p.into_inner()).clone();
                let detail = if max > 0 {
                    format!("retry {attempt}/{max}: {reason}")
                } else {
                    format!("retry: {reason}")
                };
                emit("task_progress", json!({
                    "agent": name, "taskId": task_key, "callId": call_key, "step": step,
                    "kind": "model", "tool": "model", "detail": detail, "model": model,
                    "log": redact_log(&detail, &secrets),
                    "background": bg, "sessionId": session
                }));
            }
            _ => {}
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
    // The parent's resolved round cap (--max-tool-rounds / maxTurns); default 64.
    agent.max_turns = ctx.max_turns;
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
                let partial = partial_report(
                    &sub_store
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .all_messages(),
                    8000,
                );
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
    _worker.finish(ok);
    let cost = agent.total_cost_usd();
    // Include turns before compaction as well. Only numerical usage leaves the child.
    let mut usage = json!({"input":0,"output":0,"cacheRead":0,"cacheWrite":0});
    for e in sub_store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .entries()
    {
        if e["kind"] == "message" && e["message"]["role"] == "assistant" {
            for key in ["input", "output", "cacheRead", "cacheWrite"] {
                let tokens = e["message"]["usage"][key].as_u64().unwrap_or(0);
                usage[key] = json!(usage[key].as_u64().unwrap_or(0) + tokens);
            }
        }
    }
    // Refresh the shared snapshot with the final figures (the turn listener already tracked
    // them; this keeps it exact even if the final report differs from the per-turn sums).
    // Whoever ends the wait emits the child's single `task_done` with these.
    {
        let mut st = child_usage.lock().unwrap_or_else(|p| p.into_inner());
        st["usage"] = usage.clone();
        st["costUsd"] = json!(cost);
    }
    let done = json!({"id": id, "agent": def.name, "description": desc, "ok": ok, "sessionId": sid, "costUsd": cost, "usage": usage, "background": background, "model": model_id});
    (text, ok, sid, done)
}

/// The parent's `task` runner: foreground runs inline; `__background` starts a thread whose report
/// is delivered to the parent's inbox.
pub fn task_runner(ctx: Arc<SubCtx>) -> TaskRunner {
    let cfg = {
        let l = ctx.live.lock().unwrap_or_else(|p| p.into_inner());
        crate::project_config::resolve_config(&l.cwd).0
    };
    Arc::new(
        move |def: &crate::task::SubAgentDef,
              input: &Value,
              call_id: &str,
              abort: &Arc<AtomicBool>,
              parent_deadline: Option<std::time::Instant>| {
            use std::sync::atomic::Ordering::SeqCst;
            if input["__background"] == json!(true) {
                if ctx.running.load(SeqCst) >= MAX_BG_TASKS {
                    return json!({"error": format!("{MAX_BG_TASKS} background tasks already running; wait for one to report")});
                }
                let id = format!("t{}", ctx.seq.fetch_add(1, SeqCst) + 1);
                ctx.running.fetch_add(1, SeqCst);
                let (c, d, i, tid) = (ctx.clone(), def.clone(), input.clone(), id.clone());
                let cid = call_id.to_string();
                let cu: Shared<Value> = Default::default();
                std::thread::spawn(move || {
                    let (text, ok, sid, done) =
                        run_sub(&c, &d, &i, &cid, Arc::new(AtomicBool::new(false)), &tid, true, &cu);
                    // Background tasks have no waiter: this thread is the single accounting
                    // owner and charges its own child once, through the shared finish lane.
                    finish_child(&c, &done);
                    let note = format!(
                        "（后台任务 {tid} · {}：{} {} · session {} · {}）\n{text}",
                        d.name,
                        i["description"].as_str().unwrap_or(""),
                        if ok { "完成" } else { "失败" },
                        crate::session::short_id(&sid),
                        done["model"].as_str().unwrap_or("?")
                    );
                    let busy = {
                        let mut ib = c.inbox.lock().unwrap_or_else(|p| p.into_inner());
                        if ib.is_busy() {
                            ib.push_raw(&note);
                            true
                        } else {
                            false
                        }
                    };
                    if !busy {
                        let _ = c.store.lock().unwrap_or_else(|p| p.into_inner()).append_message(
                            json!({"role":"user","content":[{"type":"text","text":note}]}),
                            None,
                        );
                    }
                    c.running.fetch_sub(1, SeqCst);
                });
                return json!({"id": id});
            }
            let id = format!("t{}", ctx.seq.fetch_add(1, SeqCst) + 1);
            // No foreground sub-agent may hold the parent turn forever. `reasoner` keeps its own
            // short `reasonerTimeoutSeconds` budget; every other agent gets
            // `subagentTimeoutSeconds` (30 minutes by default), and BOTH are capped by the
            // parent turn's remaining `waitGuard.turnMinutes`. On expiry the child is cancelled
            // on its own abort flag and the parent receives a tool error so the turn can stop or
            // continue. The child runs on its own flag: a Ctrl+C still propagates, no other
            // task changes. Accounting: this waiting lane is the child's single accounting
            // owner. `run_sub` only keeps the shared usage snapshot current; whoever ends the
            // wait emits the one `task_done` — normal completion (full result), timeout/abort
            // (whatever the snapshot had reached), or panic (likely zero). A timeout charges
            // only usage received by the deadline, never a late finisher's, and never waits for
            // one.
            let configured = if def.name == "reasoner" {
                reasoner_timeout_secs(&cfg)
            } else {
                subagent_timeout_secs(&cfg)
            };
            let (wait_budget, cut_by_turn) =
                foreground_wait_budget(parent_deadline, std::time::Instant::now(), configured);
            let timeout_secs = wait_budget.as_secs_f64();
            // The child sends its full result over this channel when it ends; the wait reads the
            // channel directly — no handle join, no result copy.
            let (tx, rx) = std::sync::mpsc::channel::<(String, bool, String, Value)>();
            let child_abort = Arc::new(AtomicBool::new(false));
            // Usage snapshot, kept current by the child's own turn_end listener. This lane reads
            // it if it stops waiting before the child reports.
            let child_usage: Shared<Value> = Arc::new(Mutex::new(json!({"usage": {"input":0,"output":0,"cacheRead":0,"cacheWrite":0}, "costUsd": 0.0})));
            std::thread::spawn({
                let (c, d, i, ca, tid, cu) =
                    (ctx.clone(), def.clone(), input.clone(), child_abort.clone(), id.clone(), child_usage.clone());
                let cid = call_id.to_string();
                move || {
                    // Best-effort: if the parent already left (timeout/abort) this send fails
                    // and the thread simply drops its result; it never charges.
                    let r = run_sub(&c, &d, &i, &cid, ca, &tid, false, &cu);
                    if tx.send(r).is_err() {
                        return;
                    }
                    // Nobody is left to charge: this lane ends here without a `task_done`.
                }
            });
            let started = std::time::Instant::now();
            // Wait in short slices so a parent abort is noticed promptly; the deadline and the
            // abort both end the wait early, the child keeps running detached. `left` is the
            // full budget minus the time already waited; when the remaining time runs out,
            // `recv_timeout`'s own wait — not a coarse second check — ends it within a few ms.
            let wait = loop {
                let left = wait_budget.saturating_sub(started.elapsed());
                if left.is_zero() {
                    break Err(());
                }
                let tick = left.min(std::time::Duration::from_millis(20));
                match rx.recv_timeout(tick) {
                    Ok(r) => break Ok(r),
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break Err(()),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        // A parent abort (Ctrl+C) is just as fatal to the wait as the deadline:
                        // stop waiting, detach the child on its own flag, and report an
                        // interruption. Never touch the parent's flag.
                        if abort.load(SeqCst) {
                            child_abort.store(true, SeqCst);
                            let record = freeze_child_accounting(
                                &child_usage, &def.name, &id, input, false, false,
                            );
                            finish_child(&ctx, &record);
                            return json!({"text": "aborted", "isError": true, "sessionId": Value::Null});
                        }
                    }
                }
            };
            match wait {
                Ok((text, ok, sid, done)) => {
                    // Normal completion: this lane is the single accounting owner.
                    finish_child(&ctx, &done);
                    json!({"text": text, "ok": ok, "sessionId": sid, "model": done["model"]})
                }
                Err(_) => {
                    // Timeout or a dead child: cancel the wedged call and stop waiting; the
                    // child keeps running on its own thread and is never charged from here.
                    // Only usage received by the deadline goes into its single accounting
                    // record; a late finisher charges nothing, ever.
                    child_abort.store(true, SeqCst);
                    let record =
                        freeze_child_accounting(&child_usage, &def.name, &id, input, false, true);
                    finish_child(&ctx, &record);
                    let message = if cut_by_turn {
                        format!(
                            "this turn's time budget ran out while waiting for sub-agent {}; its task was cancelled — resume with another prompt if you still need it",
                            def.name
                        )
                    } else {
                        format!(
                            "{} did not report within {}s; its task was cancelled — the parent turn continues and a late result is not delivered",
                            def.name,
                            crate::serve::jsnum(timeout_secs)
                        )
                    };
                    json!({"text": message, "isError": true, "sessionId": Value::Null})
                }
            }
        },
    )
}

/// A bus both lanes can reach: the agent emits through it; the immediate lane (e.g. /cd) too.
#[derive(Clone)]
pub struct SharedBus(pub Arc<std::sync::Mutex<HostBus>>);
impl EventSink for SharedBus {
    fn emit(&mut self, name: &str, payload: &mut Value) -> Option<Value> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).emit(name, payload)
    }
}

#[cfg(test)]
mod worker_book_tests {
    use super::*;
    use crate::background::{worker_session_item, BgKind, BgStatus, OnComplete};

    fn running_worker() -> BgWorkItem {
        let mut w = worker_session_item(&json!({
            "kind": "meta", "id": "w1", "name": "task:code do it", "cwd": "/p",
            "createdAt": "2026-12-19T10:00:00.000Z", "parent": "p",
        }));
        w.uid = "worker:p:w1".into();
        w.status = BgStatus::Running;
        w.ended_at = None;
        w.on_complete = OnComplete::Notify;
        w.kind = BgKind::Task;
        w
    }

    /// The book's live transitions emit the one typed `background` frame shape, exactly once
    /// each: `started` when the book takes the worker Running, `finished` (with the final
    /// status and end time) when the `WorkerMark` guard finalizes it.
    #[test]
    fn worker_book_transitions_emit_background_frames_exactly_once() {
        let workers: Shared<BTreeMap<String, BgWorkItem>> = Default::default();
        let frames: Shared<Vec<Value>> = Default::default();
        let emit: Arc<dyn Fn(&str, Value) + Send + Sync> = {
            let frames = frames.clone();
            Arc::new(move |_name: &str, p: Value| {
                frames.lock().unwrap().push(p);
            })
        };

        // what run_sub does when the book takes the worker
        let item = running_worker();
        worker_started(&workers, &emit, item.clone());
        assert_eq!(
            workers.lock().unwrap()["worker:p:w1"].status,
            BgStatus::Running
        );

        // whatever way run_sub returns, the guard writes the final status and fires the frame
        let mark = WorkerMark {
            workers: workers.clone(),
            uid: item.uid.clone(),
            ok: false,
            emit: emit.clone(),
        };
        drop(mark);

        let fs = frames.lock().unwrap();
        assert_eq!(fs.len(), 2, "one started + one finished: {fs:?}");
        assert_eq!(fs[0]["type"], "background");
        assert_eq!(fs[0]["event"], "started");
        assert_eq!(fs[0]["item"]["uid"], "worker:p:w1");
        assert_eq!(fs[0]["item"]["kind"], "task");
        assert_eq!(fs[0]["item"]["status"], "running");
        assert_eq!(
            fs[0]["pendingReconcile"],
            false,
            "a worker's onComplete is notify, not continue"
        );
        assert_eq!(fs[1]["type"], "background");
        assert_eq!(fs[1]["event"], "finished");
        assert_eq!(fs[1]["item"]["status"], "failed", "ok=false → failed");
        assert_eq!(fs[1]["item"]["uid"], "worker:p:w1");
        assert!(
            fs[1]["item"]["endedAt"].is_string(),
            "the final row carries its end time: {fs:?}"
        );
        assert_eq!(
            workers.lock().unwrap()["worker:p:w1"].status,
            BgStatus::Failed
        );
    }

    /// Live workers replace their persisted session row (matched by session id, even across a
    /// parent uid change) and keep the book's order; history-only rows follow unchanged.
    #[test]
    fn merge_workers_overlays_live_over_persisted_sessions() {
        let meta = |id: &str, parent: &str, created: &str| {
            json!({"kind": "meta", "id": id, "name": format!("task: {id}"), "cwd": "/p",
                   "createdAt": created, "parent": parent})
        };
        let hist_done = {
            let mut h = worker_session_item(&meta("w-done", "p", "2026-12-18T09:00:00.000Z"));
            h.status = BgStatus::Done;
            h
        };
        let hist_stale = worker_session_item(&meta("w-live", "p", "2026-12-18T10:00:00.000Z"));
        let mut running = worker_session_item(&meta("w-live", "p", "2026-12-18T10:00:00.000Z"));
        running.uid = "worker:p:w-live".into();
        running.status = BgStatus::Running;
        running.ended_at = None;
        running.on_complete = OnComplete::Notify;
        running.kind = BgKind::Task;

        let mut live = BTreeMap::new();
        live.insert(running.uid.clone(), running.clone());
        let merged = merge_workers(&live, vec![hist_done.clone(), hist_stale]);
        assert_eq!(merged, vec![running, hist_done]);

        // A finished live worker keeps its book status: the history row for it still drops.
        live.get_mut("worker:p:w-live").unwrap().status = BgStatus::Failed;
        let merged = merge_workers(&live, vec![]);
        assert_eq!(merged[0].status, BgStatus::Failed);
    }
}

#[cfg(test)]
mod task_log_tests {
    use super::*;

    /// The inline log keeps the whole command, never the 120-char gist the live line shows.
    #[test]
    fn subagent_log_step_keeps_the_whole_command() {
        let long = format!("echo {}", "x".repeat(500));
        let p = json!({"call": {"name": "bash", "input": {"command": long}}});
        let (tool, text) = task_log_step(&p);
        assert_eq!(tool, "bash");
        assert!(text.contains(&"x".repeat(500)), "whole command: {text}");
        assert!(text.chars().count() > 120, "longer than the live gist");
        let (tool, text) = task_log_step(&json!({"call": {"name": "grep", "input": {"pattern": "fn main"}}}));
        assert_eq!((tool.as_str(), text.as_str()), ("grep", "fn main"));
    }

    /// Output is the text blocks joined per line — images/structured payloads stay out.
    #[test]
    fn subagent_log_result_reads_text_blocks_only() {
        let r = json!({"content": [
            {"type": "text", "text": "line one"},
            {"type": "image", "data": "AAAA"},
            {"type": "text", "text": "line two"}
        ]});
        assert_eq!(task_log_result(&r).as_deref(), Some("line one\nline two"));
        assert_eq!(task_log_result(&json!({"content": []})), None);
        assert_eq!(task_log_result(&json!({"content": [{"type": "text", "text": "   \n"}]})), None);
    }

    /// The child's public text only: thinking/reasoning and tool_use blocks are never logged.
    #[test]
    fn subagent_log_message_skips_private_reasoning() {
        let msg = json!({"role": "assistant", "content": [
            {"type": "thinking", "thinking": "SECRET PRIVATE REASONING"},
            {"type": "text", "text": "public words"},
            {"type": "tool_use", "id": "x", "name": "bash", "input": {"command": "ls"}}
        ]});
        assert_eq!(task_log_message(&msg).as_deref(), Some("public words"));
        assert!(task_log_message(&json!({"role": "user", "content": [{"type": "text", "text": "hi"}]})).is_none());
        assert!(task_log_message(&json!({"role": "assistant", "content": [{"type": "thinking", "thinking": "only thinking"}]})).is_none());
    }

    #[test]
    fn subagent_log_preserves_long_events() {
        let long = format!("{} END", "x".repeat(8000));
        let msg = json!({"role":"assistant", "content":[{"type":"text", "text":long}]});
        let call = json!({"call":{"name":"bash","input":{"command":long}}});
        assert!(task_log_step(&call).1 == long);
        assert!(task_log_result(&msg).unwrap() == long);
        assert!(task_log_message(&msg).unwrap() == long);
        assert!(redact_log(&long, &[]) == long);
    }

    #[test]
    fn subagent_log_text_is_redacted() {
        let secrets = vec![crate::redact::Secret {
            name: "API_KEY".into(),
            value: "sk-abcdef0123456789abcdef".into(),
        }];
        let text = redact_log("curl -H 'key: sk-abcdef0123456789abcdef' https://x", &secrets);
        assert!(!text.contains("sk-abcdef0123456789abcdef"), "secret removed: {text}");
        assert!(text.contains("[REDACTED API_KEY]"), "named replacement: {text}");
        let long = "y".repeat(8000);
        assert_eq!(redact_log(&long, &[]).chars().count(), 8000);
    }

    #[test]
    fn foreground_task_budget_respects_both_the_config_and_the_parent_deadline() {
        let now = std::time::Instant::now();
        let (budget, cut) = foreground_wait_budget(None, now, SUBAGENT_TIMEOUT_SECS);
        assert_eq!(budget.as_secs(), 1800);
        assert!(!cut);
        let (budget, cut) = foreground_wait_budget(
            Some(now + std::time::Duration::from_secs(11)),
            now,
            1800.0,
        );
        assert_eq!(budget.as_secs(), 11, "the parent turn deadline cuts the sub-agent");
        assert!(cut);
        let (budget, cut) = foreground_wait_budget(
            Some(now + std::time::Duration::from_secs(3600)),
            now,
            120.0,
        );
        assert_eq!(budget.as_secs(), 120, "the task-specific timeout still applies");
        assert!(!cut);
        let (budget, cut) =
            foreground_wait_budget(Some(now - std::time::Duration::from_secs(1)), now, 120.0);
        assert!(budget.is_zero(), "an already expired turn wait is immediate");
        assert!(cut);

        assert_eq!(subagent_timeout_secs(&json!({})), 1800.0);
        assert_eq!(subagent_timeout_secs(&json!({"subagentTimeoutSeconds": 7})), 7.0);
        assert_eq!(subagent_timeout_secs(&json!({"subagentTimeoutSeconds": 0})), 1800.0);
        assert_eq!(subagent_timeout_secs(&json!({"subagentTimeoutSeconds": -1})), 1800.0);
    }

    #[test]
    fn bounded_external_tool_stops_waiting_at_the_deadline_or_interrupt() {
        // Deadline: the worker is still parked, the caller returns promptly and drops its result.
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let abort = Arc::new(AtomicBool::new(false));
        let t0 = std::time::Instant::now();
        let out = run_bounded_tool(
            "slow_tool",
            &abort,
            Some(std::time::Instant::now() + std::time::Duration::from_millis(80)),
            move || {
                let _ = release_rx.recv();
                "late-result"
            },
        );
        let err = out.expect_err("the deadline must end the wait");
        assert!(err.contains("time budget ran out"), "{err}");
        assert!(t0.elapsed() < std::time::Duration::from_secs(1), "waited {:?}", t0.elapsed());
        let _ = release_tx.send(());

        // Interrupt: no deadline, but Ctrl+C must not wait out an external tool's own timeout.
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let abort = Arc::new(AtomicBool::new(false));
        let a = abort.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(60));
            a.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let t0 = std::time::Instant::now();
        let out = run_bounded_tool("slow_tool", &abort, None, move || {
            let _ = release_rx.recv();
            "late-result"
        });
        let err = out.expect_err("the interrupt must end the wait");
        assert!(err.contains("interrupted"), "{err}");
        assert!(t0.elapsed() < std::time::Duration::from_secs(1), "waited {:?}", t0.elapsed());
        let _ = release_tx.send(());
    }

    #[test]
    fn web_fetch_obeys_the_parent_turn_deadline_instead_of_its_own_30s_timeout() {
        let _guard = crate::env_guard();
        let saved = std::env::var_os("NO_PROXY");
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            use std::io::Read;
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 8192];
            loop {
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 || String::from_utf8_lossy(&buf[..n]).contains("\r\n\r\n") {
                    break;
                }
            }
            let _ = release_rx.recv_timeout(std::time::Duration::from_secs(10));
        });
        let mut tools = Toolset {
            mcp: Default::default(),
            sub_agents: vec![],
            task: None,
            ask_secret: None,
            readonly: false,
            child_env: Default::default(),
        };
        let abort = Arc::new(AtomicBool::new(false));
        let t0 = std::time::Instant::now();
        let out = tools
            .execute_call(
                "c1",
                "web_fetch",
                &json!({"url": format!("http://{addr}/slow")}),
                ".",
                "s-parent",
                &abort,
                Some(std::time::Instant::now() + std::time::Duration::from_millis(120)),
            )
            .expect("web_fetch is a known built-in");
        let elapsed = t0.elapsed();
        let _ = release_tx.send(());
        let _ = server.join();
        match saved {
            Some(v) => std::env::set_var("NO_PROXY", v),
            None => std::env::remove_var("NO_PROXY"),
        }
        assert_eq!(out["isError"], json!(true), "{out}");
        let text = out["content"][0]["text"].as_str().unwrap_or("");
        assert!(text.contains("time budget ran out"), "the tool error names the budget: {out}");
        assert!(elapsed < std::time::Duration::from_secs(2), "waited {elapsed:?}");
    }

    #[test]
    fn the_task_tool_forwards_the_parent_turn_deadline_to_the_runner() {
        let seen: Shared<Option<std::time::Instant>> = Arc::new(Mutex::new(None));
        let remember = seen.clone();
        let run: TaskRunner = Arc::new(move |_def, _input, _call_id, _abort, deadline| {
            *remember.lock().unwrap_or_else(|p| p.into_inner()) = deadline;
            json!({"text": "ok", "ok": true, "sessionId": "s-child", "model": "m/x"})
        });
        let mut tools = Toolset {
            mcp: Default::default(),
            sub_agents: vec![],
            task: Some(run),
            ask_secret: None,
            readonly: false,
            child_env: Default::default(),
        };
        let abort = Arc::new(AtomicBool::new(false));
        let deadline = Some(std::time::Instant::now() + std::time::Duration::from_secs(17));
        let out = tools
            .execute_call(
                "c1",
                "task",
                &json!({"agent": "general", "description": "do it", "prompt": "work"}),
                ".",
                "s-parent",
                &abort,
                deadline,
            )
            .expect("task is a known tool");
        assert_eq!(
            *seen.lock().unwrap_or_else(|p| p.into_inner()),
            deadline,
            "the runner must see the parent turn deadline"
        );
        assert!(out["content"][0]["text"].as_str().is_some_and(|t| t.contains("ok")), "{out}");

        // A background task is detached from this turn: no parent deadline is forwarded.
        *seen.lock().unwrap_or_else(|p| p.into_inner()) = Some(std::time::Instant::now());
        let started = tools
            .execute_call(
                "c2",
                "task",
                &json!({"agent": "explore", "description": "bg", "prompt": "work", "background": true}),
                ".",
                "s-parent",
                &abort,
                deadline,
            )
            .expect("task is a known tool");
        assert!(
            started["content"][0]["text"]
                .as_str()
                .is_some_and(|t| t.to_lowercase().contains("background task")),
            "{started}"
        );
        assert_eq!(
            *seen.lock().unwrap_or_else(|p| p.into_inner()),
            None,
            "a detached background task gets no parent deadline"
        );
    }

    #[test]
    fn ask_secret_tool_saves_the_value_without_returning_it() {
        let _guard = crate::env_guard();
        let dir = std::env::temp_dir().join(format!("tango-ask-secret-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &dir);
        let abort = Arc::new(AtomicBool::new(false));
        let mut read_only = Toolset {
            mcp: Default::default(),
            sub_agents: vec![],
            task: None,
            ask_secret: None,
            readonly: false,
            child_env: Default::default(),
        };
        // no interactive client: not offered, and a direct call explains why
        assert!(!read_only.has("ask_secret"));
        assert!(!read_only.schemas().iter().any(|s| s["name"] == "ask_secret"));
        let r = read_only
            .execute_call("c0", "ask_secret", &json!({"name":"LOCAL_X_API_KEY"}), ".", "s", &abort, None)
            .unwrap();
        assert_eq!(r["isError"], true, "{r}");
        // an interactive client answers: the value reaches ~/.tango/env, never the result
        let seen = Arc::new(std::sync::Mutex::new((String::new(), String::new())));
        let seen2 = seen.clone();
        let mut tools = Toolset {
            mcp: Default::default(),
            sub_agents: vec![],
            task: None,
            ask_secret: Some(Arc::new(move |name: &str, prompt: &str| {
                *seen2.lock().unwrap() = (name.to_string(), prompt.to_string());
                Some("sk-super-secret\n".to_string())
            })),
            readonly: false,
            child_env: Default::default(),
        };
        assert!(tools.has("ask_secret"));
        assert!(tools.schemas().iter().any(|s| s["name"] == "ask_secret"));
        let r = tools
            .execute_call(
                "c1",
                "ask_secret",
                &json!({"name":"LOCAL_X_API_KEY","prompt":"key for 10.0.0.2:11434"}),
                ".",
                "s",
                &abort,
                None,
            )
            .unwrap();
        let text = r["content"][0]["text"].as_str().unwrap_or("");
        assert!(text.contains("LOCAL_X_API_KEY"), "{text}");
        assert!(!text.contains("sk-super-secret"), "value leaked: {text}");
        assert_eq!(r.get("isError"), None, "{r}");
        let (asked_name, asked_prompt) = seen.lock().unwrap().clone();
        assert_eq!((asked_name.as_str(), asked_prompt.as_str()), ("LOCAL_X_API_KEY", "key for 10.0.0.2:11434"));
        assert_eq!(
            crate::env_file::env_file_values().get("LOCAL_X_API_KEY").map(String::as_str),
            Some("sk-super-secret")
        );
        // a cancelled prompt saves nothing and reports it
        let mut cancelled = Toolset {
            mcp: Default::default(),
            sub_agents: vec![],
            task: None,
            ask_secret: Some(Arc::new(|_: &str, _: &str| None)),
            readonly: false,
            child_env: Default::default(),
        };
        let r = cancelled
            .execute_call("c2", "ask_secret", &json!({"name":"OTHER_KEY"}), ".", "s", &abort, None)
            .unwrap();
        assert_eq!(r["isError"], true);
        assert!(!crate::env_file::env_file_values().contains_key("OTHER_KEY"));
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn scheduled_task_env_reaches_bash_children_without_touching_process_env() {
        let _guard = crate::env_guard();
        let save = |k: &str| std::env::var_os(k);
        let saved_name = save(crate::scheduler::SCHEDULED_TASK_NAME_ENV);
        let saved_sid = save(crate::scheduler::SCHEDULED_SESSION_ID_ENV);
        let dir = std::env::temp_dir().join(format!("tango-sched-env-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let abort = Arc::new(AtomicBool::new(false));
        let env = crate::scheduler::scheduled_child_env("nightly digest", "sess-actual-42");
        let command = json!({
            "command": "printf '%s|%s' \"$TANGO_SCHEDULED_TASK_NAME\" \"$TANGO_SCHEDULED_SESSION_ID\""
        });
        let mut task_tools = Toolset {
            mcp: Default::default(),
            sub_agents: vec![],
            task: None,
            ask_secret: None,
            readonly: false,
            child_env: env,
        };
        let out = task_tools
            .execute_call("c1", "bash", &command, &dir.to_string_lossy(), "sess-actual-42", &abort, None)
            .unwrap();
        assert_eq!(out["isError"], json!(false), "{out}");
        let text = out["content"][0]["text"].as_str().unwrap_or("");
        assert!(text.contains("nightly digest|sess-actual-42"), "scheduled env reaches bash: {text}");
        // A sibling agent without the per-agent map sees neither variable, and the process env
        // itself was never modified.
        let mut plain = Toolset {
            mcp: Default::default(),
            sub_agents: vec![],
            task: None,
            ask_secret: None,
            readonly: false,
            child_env: Default::default(),
        };
        let out = plain
            .execute_call("c2", "bash", &command, &dir.to_string_lossy(), "s-other", &abort, None)
            .unwrap();
        let text = out["content"][0]["text"].as_str().unwrap_or("");
        assert_eq!(text, "|", "a plain agent has no scheduled env: {text}");
        assert_eq!(save(crate::scheduler::SCHEDULED_TASK_NAME_ENV), saved_name);
        assert_eq!(save(crate::scheduler::SCHEDULED_SESSION_ID_ENV), saved_sid);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
