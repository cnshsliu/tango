//! src/cli.ts: `tango` outside the TUI — one-shot prompts (text or --format json), --models,
//! --sessions, `task`, `doctor`, `repl`, `serve`, `tui`. `run` is the whole command line.
use crate::agent::{Agent, Inbox, Live, LiveContext, Shared};
use crate::host::{HostBus, HttpModel, Listener, PermState, SharedBus, Toolset};
use crate::serve::{interface_language, parse_language, resolve_session_id, sessions_dir, VERSION, Opened};
use serde_json::{json, Value};
use std::io::{BufRead, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

pub const HELP: &str = r#"tango __V__ — a light agent harness

usage:
  tango                  fullscreen TUI (new session)
  tango -c               TUI, continue the most recent session
  tango -r <id>          TUI, resume a session by id or prefix
  tango -r               TUI, pick the session from a list first, then resume it
  tango -m <model>       pick a model (see --models)
  tango [prompt...]      run one prompt and exit (scripts, pipes)
  tango --models         list models and which have keys
  tango --sessions       list sessions, newest first
  tango task             list scheduled tasks
  tango task add <name> <interval:30m|2h> <prompt...> [--mode auto]
  tango task rm <name>   remove a task
  tango task run [--loop]  run due tasks once, or keep running as a daemon
  tango serve            JSONL protocol on stdin/stdout for external UIs (TUI, web)
  tango repl             line-mode REPL (dev fallback when the TUI isn't built)
  tango doctor           the /doctor checks in the shell (git, keys, proxy, servers); no session
options:
  --cwd <dir>            work in <dir> (default: current directory)
  --language <lang>      TUI text in zh or en, for this run; auto (default) reads LC_ALL,
                         LC_MESSAGES, LANG — a zh locale is Chinese, anything else English
  -y / --yes             run risky commands without asking
  --format json          one-shot runs print JSON lines (start, step_start, text, tool_use,
                         step_finish, error, done) instead of text
  --max-tool-rounds [n]  cap model→tool rounds for this run (1-500; default maxTurns, 64)
  --readonly             block all writes and shell commands
  -h / --help, -V / --version

permissions (default "ask"): reads and edits inside the working directory run freely;
deletes, git push/reset, sudo, writes outside cwd and similar ask first. One-shot runs
cannot ask, so those calls are refused unless --yes is given."#;

pub const CMD_HELP: &str = r#"commands:
  /model <id>  switch model (saved as default)
  /models      list models
  /mode [confirm|ask|auto|readonly]  show or change permission mode
  /sessions    list sessions, newest first
  /compact     summarize and drop older context
  /save-as-skill [描述]  save this session's flow as a skill draft (then /save-as-skill finish <file>)
  /cost        session cost
  /new         start a fresh session
  /help        this
  /exit        quit (ctrl+d also works, ctrl+c interrupts a running turn)"#;

#[derive(Default, Debug, PartialEq, Clone)]
pub struct Args {
    pub help: bool,
    pub version: bool,
    pub list_models: bool,
    pub list_sessions: bool,
    pub cont: bool,
    pub resume: Option<String>,
    /// -r with no id: the TUI opens the session picker first
    pub pick: bool,
    pub model: Option<String>,
    pub cwd: Option<String>,
    pub language: Option<String>,
    pub input: Option<String>,
    pub yes: bool,
    pub readonly: bool,
    /// one-shot output: human text (default) or JSON lines
    pub format: Option<String>,
    pub max_tool_rounds: Option<u32>,
    pub task: Option<Vec<String>>,
    pub serve: bool,
    pub tui: bool,
    pub repl: bool,
    pub doctor: bool,
}

/// Number(raw) for the flags that take a count: integers only, hex and exponents included.
fn js_number(raw: Option<&str>) -> Option<f64> {
    let raw = raw?.trim();
    if let Some(h) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        return u64::from_str_radix(h, 16).ok().map(|n| n as f64);
    }
    if raw.is_empty() {
        return Some(0.0);
    }
    raw.replace('+', "").parse::<f64>().ok()
}

pub fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut rest: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let v = argv[i].as_str();
        let next = argv.get(i + 1).map(String::as_str);
        match v {
            "-y" | "--yes" => a.yes = true,
            "--readonly" => a.readonly = true,
            "--format" => {
                let f = next;
                if f != Some("json") && f != Some("text") {
                    return Err(format!("--format: expected json or text, got {}", f.unwrap_or("(nothing)")));
                }
                a.format = f.map(String::from);
                i += 1;
            }
            "--max-tool-rounds" => {
                let n = js_number(next);
                if !n.is_some_and(|n| n.is_finite() && n.fract() == 0.0 && (1.0..=500.0).contains(&n)) {
                    return Err(format!("--max-tool-rounds: expected an integer 1-500, got {}", next.unwrap_or("(nothing)")));
                }
                a.max_tool_rounds = n.map(|n| n as u32);
                i += 1;
            }
            "-h" | "--help" => a.help = true,
            "-V" | "--version" => a.version = true,
            "--models" => a.list_models = true,
            "--sessions" => a.list_sessions = true,
            "-c" | "--continue" => a.cont = true,
            "-r" | "--resume" => {
                // a bare -r picks from the session list first
                match next {
                    Some(v) if !v.starts_with('-') => {
                        a.resume = Some(v.to_string());
                        i += 1;
                    }
                    _ => a.pick = true,
                }
            }
            "-m" | "--model" => {
                a.model = next.map(String::from);
                i += 1;
            }
            "--cwd" => {
                a.cwd = next.map(String::from);
                i += 1;
            }
            "--language" => {
                let value = next;
                if parse_language(value.unwrap_or("")).is_none() {
                    return Err(format!("--language: expected zh, en or auto, got {}", value.unwrap_or("(nothing)")));
                }
                a.language = value.map(String::from);
                i += 1;
            }
            other => rest.push(other),
        }
        i += 1;
    }
    match rest.first() {
        Some(&"task") => a.task = Some(rest[1..].iter().map(|s| s.to_string()).collect()),
        Some(&"serve") => a.serve = true,
        Some(&"tui") => a.tui = true,
        Some(&"repl") => a.repl = true,
        Some(&"doctor") => a.doctor = true,
        Some(_) => a.input = Some(rest.join(" ")),
        None => {}
    }
    Ok(a)
}

pub type A = Agent<HttpModel, Toolset, SharedBus, LiveContext>;

fn dim(s: &str) -> String { format!("\x1b[2m{s}\x1b[0m") }
fn red(s: &str) -> String { format!("\x1b[31m{s}\x1b[0m") }
fn cyan(s: &str) -> String { format!("\x1b[36m{s}\x1b[0m") }
fn yellow(s: &str) -> String { format!("\x1b[33m{s}\x1b[0m") }

pub fn text_of(m: &Value) -> String {
    m["content"].as_array().map(|a| a.iter().filter(|b| b["type"] == "text").map(|b| b["text"].as_str().unwrap_or("")).collect::<Vec<_>>().join("\n")).unwrap_or_default()
}

fn text_of_joined(m: &Value) -> String {
    m["content"].as_array().map(|a| a.iter().filter(|b| b["type"] == "text").map(|b| b["text"].as_str().unwrap_or("")).collect::<String>()).unwrap_or_default()
}

/// One line for a tool call in the REPL / permission prompt.
fn tool_summary(call: &Value) -> String {
    let i = &call["input"];
    let key = ["command", "path", "url", "query", "pattern"].into_iter().find(|k| i[*k].is_string());
    let detail = match key {
        Some(k) => i[k].as_str().unwrap_or("").to_string(),
        None if i.is_null() => "{}".to_string(),
        None => i.to_string(),
    };
    let cut = if crate::jsstr::len16(&detail) > 90 { crate::jsstr::take16(&detail, 90) + "…" } else { detail };
    cut.replace('\n', " ")
}

pub struct Open {
    pub agent: A,
    pub store: Shared<crate::session::SessionStore>,
    pub cwd: String,
    pub moved_from: Option<String>,
    pub warning: Option<String>,
    pub sources: Vec<Value>,
    pub project: Option<Value>,
    pub config: Value,
}

/// host.openAgent + makeAgent: the session, the config layers of where it runs, the model, and
/// an agent with the hooks, the gate and checkpoints (no MCP tools: those are serve's).
pub fn open_agent(args: &Args, perm: Shared<PermState>, abort: Arc<AtomicBool>, listeners: Vec<Listener>) -> Result<Open, String> {
    let o = crate::serve::open_session(&crate::serve::Args { model: args.model.clone(), cwd: args.cwd.clone(), resume: args.resume.clone(), cont: args.cont, readonly: args.readonly, max_tool_rounds: args.max_tool_rounds })?;
    let Opened { store, cwd, moved_from, config, sources, project, model, effort } = o;
    let store: Shared<crate::session::SessionStore> = Arc::new(Mutex::new(store));
    let agent = make_agent(&store, &cwd, &config, project.as_ref(), &model, effort, args.max_tool_rounds, &perm, &abort, listeners);
    let warning = crate::config::key_problem(&agent.model());
    Ok(Open { agent, store, cwd, moved_from, warning, sources, project, config })
}

/// makeAgent: one agent on an open session (the REPL's /new builds its next one here).
#[allow(clippy::too_many_arguments)]
fn make_agent(store: &Shared<crate::session::SessionStore>, cwd: &str, config: &Value, project: Option<&Value>, model: &Value, effort: Option<String>, max_tool_rounds: Option<u32>, perm: &Shared<PermState>, abort: &Arc<AtomicBool>, listeners: Vec<Listener>) -> A {
    let config = config.clone();
    let model = model.clone();
    let store = store.clone();
    let cwd = cwd.to_string();
    let project = project.cloned();
    let (perm, abort) = (perm.clone(), abort.clone());
    {
        let mut p = perm.lock().unwrap();
        // the gate's rules follow the config of the first run that assembled an agent
        if !p.rules_set {
            p.rules_set = true;
            p.rules = config["permissions"]["allow"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
            p.extra_dirs = config["extraDirs"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
        }
    }
    let live = Arc::new(Mutex::new(Live { model: model.clone(), cwd: cwd.clone(), effort, system_suffix: None, compact_at: 0.75, total_cost_usd: 0.0 }));
    let inbox: Shared<Inbox> = Default::default();
    let sub = {
        let cfg = config.clone();
        let perm = perm.clone();
        let live = live.clone();
        let store = store.clone();
        let inbox = inbox.clone();
        let project_dir = project.as_ref().and_then(|p| p["root"].as_str().map(String::from));
        Arc::new(crate::host::SubCtx { cfg, perm, live, store, inbox, mcp: Default::default(), project_dir, seq: Default::default(), running: Default::default(), emit: Arc::new(|_, _| {}) })
    };
    let tools = Toolset { mcp: Default::default(), sub_agents: config["subAgents"].as_array().cloned().unwrap_or_default(), task: Some(crate::host::task_runner(sub)), readonly: false };
    let mut bus = HostBus::new(&config, perm.clone(), live.clone(), inbox.clone(), store.clone(), project.as_ref().and_then(|p| p["root"].as_str().map(String::from)), None);
    bus.listeners.extend(listeners);
    let mut agent = A::new(store, HttpModel, tools, SharedBus(Arc::new(Mutex::new(bus))), LiveContext, model, &cwd);
    agent.live = live;
    agent.inbox = inbox;
    agent.abort = abort;
    let max_turns = max_tool_rounds.map(|n| n as f64).or_else(|| config["maxTurns"].as_f64());
    if let Some(n) = max_turns.filter(|n| (1.0..=500.0).contains(n)) {
        agent.max_turns = n.floor() as u32;
    }
    if let Some(r) = config["retries"].as_f64() {
        agent.retries = Some(r.floor().clamp(0.0, 10.0));
    }
    agent
}

/// padEnd / padStart to a UTF-16 length.
fn pad_end(s: &str, n: usize, out: &mut String) {
    out.push_str(s);
    for _ in crate::jsstr::len16(s)..n {
        out.push(' ');
    }
}
fn pad_start(s: &str, n: usize, out: &mut String) {
    for _ in crate::jsstr::len16(s)..n {
        out.push(' ');
    }
    out.push_str(s);
}

pub fn print_models(models: &[Value], current: Option<&str>) {
    let stdout = std::io::stdout();
    let mut o = stdout.lock();
    for (platform, list) in crate::registry::group_models(models) {
        let p = platform.unwrap_or_else(|| "undefined".into());
        let label = match p.as_str() {
            "free" => "free (zero-cost models, any source)".to_string(),
            "tknet" => "tknet (own gateway)".to_string(),
            "opencode" => "opencode (opencode.ai Console tokenhub)".to_string(),
            _ => p.clone(),
        };
        let _ = writeln!(o, "{}", cyan(&label));
        for m in &list {
            let has = crate::config::has_key(m);
            let mark = if has { "✓" } else { "·" };
            let source = crate::modelutil::key_env_name(m).or_else(|| m["apiKey"].as_str().filter(|k| !k.is_empty()).map(|_| "literal key".to_string())).unwrap_or_else(|| "no key".to_string());
            let tag = match m["region"].as_str().filter(|r| !r.is_empty()) { Some(r) => format!("{r} · "), None => String::new() };
            let note = if has { format!("  {tag}{source}") } else { format!("  {tag}({})", crate::config::key_problem(m).unwrap_or_default()) };
            let absent = if crate::remote_presets::is_gateway_absent(m) { "网关上已没有 · " } else { "" };
            let efforts = crate::reasoning::efforts_for(m);
            let levels = if efforts.is_empty() { String::new() } else { format!(" · effort {}", efforts.join("/")) };
            let id = m["id"].as_str().unwrap_or("");
            let cur = if Some(id) == current { cyan("  (current)") } else { String::new() };
            let _ = writeln!(o, "  {mark} {id}{cur}{}{}", dim(&format!("{note}{levels}")), if absent.is_empty() { String::new() } else { yellow(&format!("  {absent}")) });
        }
    }
    let td = crate::paths::tango_dir();
    let _ = writeln!(o, "{}", dim(&format!("\nconfig: {}/config.json · model overrides: {}/models.json", td.display(), td.display())));
}

pub fn print_sessions(sessions: &[Value]) {
    let stdout = std::io::stdout();
    let mut o = stdout.lock();
    if sessions.is_empty() {
        let _ = writeln!(o, "{}", dim("no sessions yet"));
        return;
    }
    for s in sessions {
        // a name, else the first prompt: what tells two sessions apart when picking an id
        let what = match s.get("name").filter(|n| !n.is_null()) {
            Some(n) => n.as_str().unwrap_or("").to_string(),
            None => s["topic"].as_str().map(|t| crate::jsstr::take16(t, 60)).unwrap_or_default(),
        };
        let mut line = String::new();
        pad_end(&crate::session::short_id(s["id"].as_str().unwrap_or("")), 12, &mut line);
        line.push_str("  ");
        line.push_str(&crate::jsstr::take16(s["createdAt"].as_str().unwrap_or(""), 16));
        line.push_str("  ");
        pad_start(&crate::serve::js_num_str(&s["messages"]), 4, &mut line);
        line.push_str(" msgs  ");
        line.push_str(s["cwd"].as_str().unwrap_or(""));
        line.push_str("  ");
        line.push_str(&what);
        let _ = writeln!(o, "{line}");
    }
}

fn out_write(s: &str) {
    let stdout = std::io::stdout();
    let mut o = stdout.lock();
    let _ = o.write_all(s.as_bytes());
    let _ = o.flush();
}

/// `tango "<prompt>"`: stream the answer's text, then close the session.
pub fn run_once(agent: &mut A, input: &str) -> Result<i32, String> {
    let mut streamed = false;
    let r = agent.prompt(input, vec![], None, &mut |ev: &Value| {
        if ev["type"] == "text" {
            streamed = true;
            out_write(ev["delta"].as_str().unwrap_or(""));
        }
    });
    out_write("\n");
    let stop = match r {
        Ok(m) => m["stopReason"].as_str().unwrap_or("stop").to_string(),
        Err(e) => {
            agent.end("exit");
            return Err(e.message());
        }
    };
    agent.end("exit");
    if !streamed && stop != "aborted" {
        eprintln!("{}", dim("[model returned no text]"));
    }
    Ok(if stop == "aborted" {
        eprintln!("{}", dim("[interrupted]"));
        130
    } else {
        0
    })
}

/// `tango --format json "<prompt>"` (src/headless.ts): one JSON object per line on stdout.
struct JsonRun {
    step: u64,
    tools: u64,
    total: [u64; 4],
    cost: f64,
}

fn emit_line(event: Value) {
    out_write(&format!("{event}\n"));
}

pub const JSON_TOOL_OUTPUT_CHARS: usize = 2000;

impl JsonRun {
    fn emit(&mut self, event: Value) {
        emit_line(event);
    }
    fn on(&mut self, name: &str, p: &Value) {
        match name {
            "before_request" => {
                self.step += 1;
                self.emit(json!({"type": "step_start", "step": self.step}));
            }
            "message" => {
                let m = &p["message"];
                let text = text_of_joined(m);
                if m["role"] == "assistant" && !text.is_empty() {
                    self.emit(json!({"type": "text", "step": self.step, "text": text}));
                }
            }
            "after_tool" => {
                self.tools += 1;
                let call = &p["call"];
                let output = p["result"]["content"].as_array().map(|a| a.iter().map(|c| if c["type"] == "text" { c["text"].as_str().unwrap_or("") } else { "[image]" }).collect::<Vec<_>>().join("\n")).unwrap_or_default();
                let n = crate::jsstr::len16(&output);
                let output = if n > JSON_TOOL_OUTPUT_CHARS { format!("{}…[{} more chars]", crate::jsstr::take16(&output, JSON_TOOL_OUTPUT_CHARS), n - JSON_TOOL_OUTPUT_CHARS) } else { output };
                let input = if call["input"].is_null() { json!({}) } else { call["input"].clone() };
                self.emit(json!({"type": "tool_use", "step": self.step, "id": call["id"], "name": call["name"], "input": input, "output": output, "isError": p["result"]["isError"] == json!(true), "ms": crate::serve::jsnum(p["ms"].as_f64().unwrap_or(0.0))}));
            }
            "retry" => self.emit(json!({"type": "retry", "step": self.step, "attempt": p["attempt"], "max": p["max"], "reason": p["reason"], "delayMs": p["delayMs"]})),
            "turn_end" => {
                let u = &p["usage"];
                self.total[0] += u["input"].as_u64().unwrap_or(0);
                self.total[1] += u["output"].as_u64().unwrap_or(0);
                self.total[2] += u["cacheRead"].as_u64().unwrap_or(0);
                self.total[3] += u["cacheWrite"].as_u64().unwrap_or(0);
                self.cost += p["costUsd"].as_f64().unwrap_or(0.0);
                self.emit(json!({"type": "step_finish", "step": self.step, "stopReason": p["stopReason"], "usage": u, "costUsd": crate::serve::jsnum(p["costUsd"].as_f64().unwrap_or(0.0))}));
            }
            _ => {}
        }
    }
}

/// Resolves to the process exit code. The caller registers `run` as an agent listener.
pub fn run_json(agent: &mut A, input: &str, session_id: &str, run: &Arc<Mutex<JsonRun>>) -> i32 {
    let t0 = std::time::Instant::now();
    let mut code = 0;
    let stop;
    {
        emit_line(json!({"type": "start", "session": session_id, "model": agent.model()["id"], "cwd": agent.cwd()}));
    }
    match agent.prompt(input, vec![], None, &mut |_| {}) {
        Ok(m) => {
            stop = m["stopReason"].as_str().unwrap_or("stop").to_string();
            if stop == "aborted" {
                code = 130;
            }
        }
        Err(e) => {
            let step = run.lock().unwrap().step;
            emit_line(json!({"type": "error", "step": step, "message": e.message()}));
            stop = "error".to_string();
            code = 1;
        }
    }
    {
        let mut r = run.lock().unwrap();
        let d = json!({"type": "done", "session": session_id, "stopReason": stop, "steps": r.step, "toolCalls": r.tools, "usage": {"input": r.total[0], "output": r.total[1], "cacheRead": r.total[2], "cacheWrite": r.total[3]}, "costUsd": crate::serve::jsnum(r.cost), "ms": t0.elapsed().as_millis() as u64});
        emit_line(d);
    }
    code
}

/// The REPL's ctrl-C (TS: readline's SIGINT event): answer "n" to a pending ask, interrupt a
/// running turn, else quit. No SA_RESTART, so the blocked input read returns EINTR.
#[cfg(unix)]
mod sig {
    use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
    use std::sync::Arc;
    pub static ABORT: AtomicPtr<AtomicBool> = AtomicPtr::new(std::ptr::null_mut());
    pub static RUNNING: AtomicBool = AtomicBool::new(false);
    pub static ANSWERING: AtomicBool = AtomicBool::new(false);
    pub static ANSWER_NO: AtomicBool = AtomicBool::new(false);
    pub static QUIT: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_int(_: libc::c_int) {
        if ANSWERING.load(Ordering::SeqCst) {
            ANSWER_NO.store(true, Ordering::SeqCst);
            return;
        }
        if RUNNING.load(Ordering::SeqCst) {
            let p = ABORT.load(Ordering::SeqCst);
            if !p.is_null() {
                unsafe {
                    (*p).store(true, Ordering::SeqCst);
                }
            }
            const MSG: &[u8] = b"\n\x1b[2m^C \xe2\x80\x94 interrupting\xe2\x80\xa6\x1b[0m\n";
            unsafe {
                libc::write(1, MSG.as_ptr() as *const libc::c_void, MSG.len());
            }
            return;
        }
        QUIT.store(true, Ordering::SeqCst);
    }

    pub fn install(abort: &Arc<AtomicBool>) {
        ABORT.store(Arc::as_ptr(abort) as *mut AtomicBool, Ordering::SeqCst);
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_int as usize;
            sa.sa_flags = 0;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        }
    }
}

type Lines = Arc<Mutex<mpsc::Receiver<String>>>;

/// The next input line: None at EOF; `flag` ends the wait when ctrl-C set it (it is cleared).
fn next_line(rx: &Lines, flag: Option<&AtomicBool>) -> Option<String> {
    loop {
        if let Some(f) = flag.filter(|f| f.swap(false, Ordering::SeqCst)) {
            return None;
        }
        match rx.lock().unwrap().recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(l) => return Some(l),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
}

fn tty_out() -> bool {
    std::io::stdout().is_terminal()
}

fn print(s: &str) {
    out_write(&format!("{s}\n"));
}

/// The REPL's y/n gate: the next input line answers it.
fn repl_ask(perm: &Shared<PermState>, rx: &Lines, project: &Option<Value>) -> crate::host::AskFn {
    let (perm, rx) = (perm.clone(), rx.clone());
    let project = project.clone();
    Arc::new(move |call: &Value, reason: &str| {
        out_write(&format!("\n{} {}: {}\n  {} — allow? [y/N/a=always] ", red("?"), call["name"].as_str().unwrap_or(""), tool_summary(call), dim(reason)));
        #[cfg(unix)]
        sig::ANSWERING.store(true, Ordering::SeqCst);
        #[cfg(unix)]
        let line = next_line(&rx, Some(&sig::ANSWER_NO));
        #[cfg(not(unix))]
        let line = next_line(&rx, None);
        #[cfg(unix)]
        sig::ANSWERING.store(false, Ordering::SeqCst);
        let a = crate::jsstr::trim(&line.unwrap_or_default()).to_lowercase();
        if a == "a" || a == "always" {
            let rules = crate::permissions::suggest_rules(call);
            if !rules.is_empty() {
                let add = |mut c: Value, rules: &[String]| {
                    let mut allow: Vec<String> = c["permissions"]["allow"].as_array().map(|x| x.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
                    for r in rules {
                        if !allow.contains(r) {
                            allow.push(r.clone());
                        }
                    }
                    c["permissions"] = json!({"allow": allow});
                    c
                };
                let where_ = match project.as_ref().and_then(|p| p["localRoot"].as_str()) {
                    Some(lr) => crate::project_config::update_local_config(lr, |c| add(c, &rules)).unwrap_or_default(),
                    None => {
                        let next = add(crate::config::load_config(), &rules);
                        let _ = crate::config::update_config(|m| {
                            if let Value::Object(n) = next {
                                *m = n;
                            }
                        });
                        "config.json".to_string()
                    }
                };
                let mut p = perm.lock().unwrap();
                for r in &rules {
                    if !p.rules.contains(r) {
                        p.rules.push(r.clone());
                    }
                }
                drop(p);
                let s = if rules.len() > 1 { "s" } else { "" };
                print(&dim(&format!("allow rule{s} saved ({where_}): {} · /permissions rm <rule> undoes it", rules.join(" · "))));
            } else {
                perm.lock().unwrap().mode = "auto".to_string();
                print(&dim("nothing to remember for this call — permission mode → auto for this session"));
            }
        }
        a == "y" || a == "yes" || a == "a" || a == "always"
    })
}

/// The REPL's one-line tool printer (TTY only) and retry notes on stderr, after the gate.
fn repl_listeners() -> Vec<Listener> {
    let before: Listener = Box::new(|name: &str, p: &mut Value| {
        if name == "before_tool" && tty_out() {
            let call = &p["call"];
            out_write(&format!("{}\n", dim(&format!("⚙ {} {}", call["name"].as_str().unwrap_or(""), tool_summary(call)))));
        }
    });
    let retry: Listener = Box::new(|name: &str, p: &mut Value| {
        if name == "retry" {
            eprintln!("{}", dim(&crate::modelutil::retry_text(p["attempt"].as_u64().unwrap_or(0), p["max"].as_u64().unwrap_or(0), p["reason"].as_str().unwrap_or(""), p["delayMs"].as_f64().unwrap_or(0.0))));
        }
    });
    vec![before, retry]
}

struct Repl {
    agent: A,
    store: Shared<crate::session::SessionStore>,
    project: Option<Value>,
    perm: Shared<PermState>,
    models: Vec<Value>,
    cfg0: Value,
    cwd: String,
    abort: Arc<AtomicBool>,
}

/// Line-mode REPL (the dev fallback). Returns false to close.
fn handle_command(r: &mut Repl, line: &str) -> Result<bool, String> {
    let body = &line[1..];
    let mut parts = body.split_whitespace();
    let cmd = parts.next().unwrap_or("");
    let arg = parts.collect::<Vec<_>>().join(" ");
    match cmd {
        "" => Ok(true),
        "help" => {
            print(CMD_HELP);
            Ok(true)
        }
        "exit" | "quit" | "q" => Ok(false),
        "models" => {
            print_models(&r.models, r.agent.model()["id"].as_str());
            Ok(true)
        }
        "model" => {
            if arg.is_empty() {
                print(&format!("current model: {}", r.agent.model()["id"].as_str().unwrap_or("")));
                return Ok(true);
            }
            match crate::config::pick_model(&r.models, &json!({}), Some(&arg)) {
                Ok(next) => {
                    let nid = next["id"].as_str().unwrap_or("").to_string();
                    r.agent.set_model(next.clone());
                    let mut cfg = r.cfg0.clone();
                    cfg["model"] = json!(nid);
                    let _ = crate::config::update_config(|m| {
                        if let Value::Object(n) = cfg {
                            *m = n;
                        }
                    });
                    let problem = if crate::config::has_key(&next) { String::new() } else { format!(" ({})", crate::config::key_problem(&next).unwrap_or_default()) };
                    print(&dim(&format!("model → {nid}{problem}")));
                }
                Err(e) => eprintln!("{}", red(&e)),
            }
            Ok(true)
        }
        "mode" => {
            if ["confirm", "ask", "auto", "readonly"].contains(&arg.as_str()) {
                r.perm.lock().unwrap().mode = arg.clone();
            } else if !arg.is_empty() {
                eprintln!("{}", red("mode must be ask, auto or readonly"));
            }
            print(&dim(&format!("permission mode: {}", r.perm.lock().unwrap().mode)));
            Ok(true)
        }
        "sessions" => {
            let list: Vec<Value> = crate::session::SessionStore::list(&sessions_dir(), false).into_iter().filter(|x| x["parent"].is_null()).collect();
            print_sessions(&list);
            Ok(true)
        }
        "compact" => {
            let ok = r.agent.compact("manual").unwrap_or(false);
            let n = r.store.lock().unwrap().message_count();
            print(&dim(&if ok { format!("compacted → {n} messages in context") } else { "nothing worth compacting".to_string() }));
            Ok(true)
        }
        "save-as-skill" | "skill" => {
            if arg == "finish" || arg == "定稿" {
                eprintln!("{}", red("usage: /save-as-skill finish <draft file>"));
                for d in crate::skills::list_drafts() {
                    print(&dim(&format!("  {d}")));
                }
                return Ok(true);
            }
            let fin = ["finish ", "定稿 "].iter().find_map(|k| arg.strip_prefix(k));
            if let Some(file) = fin {
                let root = if r.cwd.contains(".tango") { std::path::PathBuf::from(&r.cwd) } else { std::path::Path::new(&r.cwd).join(".tango").join("skills") };
                match crate::skills::promote_draft(file, &root.to_string_lossy()) {
                    Ok((_, f)) => {
                        print(&dim(&format!("skill → {f}")));
                        let g = crate::paths::tango_dir().join("skills");
                        print(&dim(&format!("(project skill: {} · global: move it to {})", root.display(), g.display())));
                    }
                    Err(e) => eprintln!("{}", red(&e)),
                }
                return Ok(true);
            }
            let msgs = r.store.lock().unwrap().all_messages();
            let first = msgs.iter().find(|m| m["role"] == "user").map(text_of).unwrap_or_default();
            let title = if arg.is_empty() { if first.is_empty() { "workflow".to_string() } else { first } } else { arg.clone() };
            let typed: Vec<crate::types::Message> = msgs.iter().filter_map(|m| serde_json::from_value(m.clone()).ok()).collect();
            match crate::skills::save_draft(&title, (!arg.is_empty()).then_some(arg.as_str()), &typed, &r.cwd) {
                Ok((f, _)) => {
                    print(&dim(&format!("draft → {f}")));
                    print(&dim("open it, write a real description + steps, then: /save-as-skill finish <file>"));
                }
                Err(e) => eprintln!("{}", red(&e)),
            }
            Ok(true)
        }
        "cost" => {
            print(&dim(&format!("${:.4} this process · {} messages in context", r.agent.total_cost_usd(), r.store.lock().unwrap().message_count())));
            Ok(true)
        }
        "new" => {
            let store = crate::session::SessionStore::create(&sessions_dir(), &r.cwd, None, None, None, None).map_err(|e| e.to_string())?;
            let store: Shared<crate::session::SessionStore> = Arc::new(Mutex::new(store));
            let (config, _, project) = crate::project_config::resolve_config(&r.cwd);
            let model = r.agent.model();
            r.agent = make_agent(&store, &r.cwd, &config, project.as_ref(), &model, None, None, &r.perm, &r.abort, repl_listeners());
            r.project = project;
            let sid = store.lock().unwrap().id.clone();
            r.store = store;
            print(&dim(&format!("new session {}", crate::session::short_id(&sid))));
            Ok(true)
        }
        _ => {
            print(&format!("{}{}", red(&format!("unknown command /{cmd} — ")), dim("/help")));
            Ok(true)
        }
    }
}

/// The line-mode REPL: stdin lines on a thread (lines typed during a turn queue up like TS).
pub fn interactive(mut r: Repl) -> Result<(), String> {
    let meta_cwd = r.store.lock().unwrap().meta().and_then(|m| m["cwd"].as_str().map(String::from)).unwrap_or_default();
    let mode = r.perm.lock().unwrap().mode.clone();
    let mid = r.agent.model()["id"].as_str().unwrap_or("").to_string();
    let sid = crate::session::short_id(&r.store.lock().unwrap().id);
    print(&dim(&format!("tango {VERSION} · {mid} · {mode} · session {sid} · {meta_cwd}")));
    print(&dim("/help for commands\n"));
    r.cfg0 = crate::config::load_config();
    r.models = crate::config::load_models();
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(l) => {
                    if tx.send(l).is_err() {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    });
    let rx: Lines = Arc::new(Mutex::new(rx));
    r.perm.lock().unwrap().ask = Some(repl_ask(&r.perm, &rx, &r.project));
    #[cfg(unix)]
    sig::install(&r.abort);
    #[cfg(unix)]
    let quit: Option<&AtomicBool> = Some(&sig::QUIT);
    #[cfg(not(unix))]
    let quit: Option<&AtomicBool> = None;
    loop {
        out_write(&cyan("› "));
        let Some(line) = next_line(&rx, quit) else { break };
        if crate::jsstr::trim(&line).is_empty() {
            continue;
        }
        if line.starts_with('/') {
            if !handle_command(&mut r, &line)? {
                break;
            }
            continue;
        }
        #[cfg(unix)]
        sig::RUNNING.store(true, Ordering::SeqCst);
        let mut streamed = false;
        let res = r.agent.prompt(&line, vec![], None, &mut |ev: &Value| {
            if ev["type"] == "text" {
                streamed = true;
                out_write(ev["delta"].as_str().unwrap_or(""));
            }
        });
        #[cfg(unix)]
        sig::RUNNING.store(false, Ordering::SeqCst);
        match res {
            Ok(msg) => {
                let stop = msg["stopReason"].as_str().unwrap_or("stop").to_string();
                if streamed {
                    out_write("\n");
                } else {
                    print(&text_of(&msg));
                }
                if stop == "aborted" {
                    print(&dim("[interrupted]"));
                }
                if tty_out() {
                    print(&dim(&format!("${:.4} · {}", r.agent.total_cost_usd(), r.agent.model()["id"].as_str().unwrap_or(""))));
                }
            }
            Err(e) => eprintln!("{}", red(&format!("error: {}", e.message()))),
        }
    }
    r.agent.end("exit");
    print(&dim(&format!("bye (${:.4} this session)", r.agent.total_cost_usd())));
    Ok(())
}

fn stderr_lines(o: &Open, red_style: bool) {
    let paint = |s: &str| if red_style { red(s) } else { s.to_string() };
    if let Some(w) = &o.warning {
        eprintln!("{}", paint(&format!("⚠ {w}")));
    }
    for src in &o.sources {
        if let Some(e) = src["error"].as_str() {
            eprintln!("{}", paint(&format!("⚠ 配置文件已跳过：{}（{e}）", src["path"].as_str().unwrap_or(""))) );
        }
    }
}

/// host.openAgent + the REPL's warnings (stderr) and tool printer.
fn open_repl_agent(args: &Args, perm: &Shared<PermState>, abort: &Arc<AtomicBool>) -> Result<Open, String> {
    // tknet's presets file: a stale copy is refreshed before the model is chosen (throttled;
    // a failure never holds up the start)
    let cfg = crate::config::load_config();
    let _ = crate::remote_presets::refresh_remote_presets(false, now_ms() as f64, &cfg);
    let o = open_agent(args, perm.clone(), abort.clone(), repl_listeners())?;
    stderr_lines(&o, true);
    // the REPL has no trust prompt: gated project keys stay off until trusted in the TUI
    if let Some(p) = o.project.as_ref().filter(|p| p["trusted"] != json!(true)) {
        let gated: Vec<&str> = p["gated"].as_array().map(|a| a.iter().filter_map(|g| g.as_str()).collect()).unwrap_or_default();
        if !gated.is_empty() {
            eprintln!("{}", dim(&format!("项目配置中的 {} 未生效（项目未信任，可在 tango TUI 中确认）", gated.join(", "))));
        }
    }
    Ok(o)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

struct RunOutcome {
    ok: bool,
    output: String,
    quiet: bool,
}

/// One scheduled task: a headless prompt in its own session; a quiet run leaves no session.
fn run_task(t: &Value, args: &Args, perm: &Shared<PermState>, abort: &Arc<AtomicBool>) -> Result<RunOutcome, String> {
    perm.lock().unwrap().mode = if t["mode"] == "auto" { "auto".into() } else { "readonly".into() };
    let mut a = args.clone();
    a.input = None;
    a.resume = None;
    a.cont = false;
    a.cwd = t["cwd"].as_str().filter(|c| !c.is_empty()).map(String::from).or_else(|| args.cwd.clone());
    a.yes = t["mode"] == "auto";
    let o = open_repl_agent(&a, perm, abort)?;
    let mut agent = o.agent;
    let msg = agent.prompt(t["prompt"].as_str().unwrap_or(""), vec![], None, &mut |_| {}).map_err(|e| e.message())?;
    agent.end("exit");
    let text = crate::jsstr::trim(&text_of(&msg)).to_string();
    let quiet = crate::scheduler::is_quiet(&text);
    if quiet {
        let _ = o.store.lock().unwrap().remove();
    }
    let stop = msg["stopReason"].as_str().unwrap_or("stop");
    let output = crate::scheduler::summarize_output(&if text.is_empty() { format!("[no text; stopReason={stop}]") } else { text }, 800);
    let hook = if quiet { None } else { crate::scheduler::feishu_webhook() };
    if let Some(h) = hook {
        if let Err(e) = crate::scheduler::send_feishu(&h, &format!("tango · {}", t["name"].as_str().unwrap_or("")), &output) {
            eprintln!("{}", red(&format!("feishu: {e}")));
        }
    }
    Ok(RunOutcome { ok: stop != "error" && stop != "aborted", output, quiet })
}

/// `tango task list | add | rm | run [--loop]`.
fn task_main(args: &Args, rest: &[String], perm: &Shared<PermState>, abort: &Arc<AtomicBool>) -> Result<i32, String> {
    let a = rest;
    let sub = a.first().map(String::as_str).unwrap_or("");
    if sub.is_empty() || sub == "list" {
        let tasks = crate::scheduler::load_tasks()?;
        let stdout = std::io::stdout();
        let mut o = stdout.lock();
        if tasks.is_empty() {
            let _ = writeln!(o, "{}", dim("no tasks yet: tango task add <name> <every> <prompt...>  (e.g. every: 30m, 2h)"));
            return Ok(0);
        }
        for t in &tasks {
            let last = crate::scheduler::last_run_at(t["name"].as_str().unwrap_or(""));
            let l = match &last {
                Some(l) => format!("{} {}", crate::jsstr::take16(l["ts"].as_str().unwrap_or(""), 16), if l["ok"] == json!(true) { "ok" } else { "FAILED" }),
                None => "never".to_string(),
            };
            let mode = t["mode"].as_str().filter(|m| !m.is_empty()).unwrap_or("readonly");
            let _ = writeln!(o, "{}  every {}m  {mode}  last: {l}", t["name"].as_str().unwrap_or(""), crate::serve::js_num_str(&t["everyMinutes"]));
            let _ = writeln!(o, "{}", dim(&format!("  {}", crate::jsstr::take16(t["prompt"].as_str().unwrap_or(""), 110))));
        }
        let _ = writeln!(o, "{}", dim("\ndaemon: tango task run --loop · run once now: tango task run"));
        return Ok(0);
    }
    if sub == "add" {
        let name = a.get(1).filter(|s| !s.is_empty());
        let every = a.get(2).filter(|s| !s.is_empty());
        let (Some(name), Some(every)) = (name, every) else { return Err("usage: tango task add <name> <interval:30m|2h> <prompt...>".into()) };
        let mut prompt: Vec<&str> = a[3..].iter().map(String::as_str).collect();
        if prompt.is_empty() {
            return Err("usage: tango task add <name> <interval:30m|2h> <prompt...>".into());
        }
        let mut mode = "readonly".to_string();
        if let Some(mi) = prompt.iter().position(|p| *p == "--mode") {
            let v = prompt.get(mi + 1).copied();
            if v != Some("auto") && v != Some("readonly") {
                return Err("--mode must be auto or readonly (headless tasks never ask)".into());
            }
            mode = v.unwrap_or_default().to_string();
            prompt.drain(mi..mi + 2);
        }
        crate::scheduler::add_task(json!({"name": name, "prompt": prompt.join(" "), "everyMinutes": crate::scheduler::parse_interval(every)?, "cwd": std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(), "mode": mode}))?;
        print(&dim(&format!("task \"{name}\" added; starts on the next \"tango task run --loop\" tick")));
        return Ok(0);
    }
    if sub == "rm" {
        let Some(n) = a.get(1).filter(|s| !s.is_empty()) else { return Err("usage: tango task rm <name>".into()) };
        let gone = crate::scheduler::remove_task(n)?;
        print(&dim(&format!("removed \"{}\"", gone["name"].as_str().unwrap_or(""))));
        return Ok(0);
    }
    if sub == "run" {
        let p = perm.clone();
        let ab = abort.clone();
        let args2 = args.clone();
        let mut runner = move |t: &Value| run_task(t, &args2, &p, &ab).map(|r| crate::scheduler::RunResult { ok: r.ok, output: r.output, quiet: r.quiet });
        if !a.iter().any(|x| x == "--loop") {
            crate::scheduler::run_due_once(&mut runner)?;
            return Ok(0);
        }
        print(&dim("tango task daemon: ctrl-c to stop"));
        let stop = Arc::new(AtomicBool::new(false));
        daemon_signals(&stop);
        crate::scheduler::daemon_loop(runner, 1.0, &stop);
        return Ok(0);
    }
    Err(format!("unknown task command \"{sub}\" (list | add | rm | run [--loop])"))
}

/// ctrl-c / SIGTERM end the task daemon.
#[cfg(unix)]
fn daemon_signals(stop: &Arc<AtomicBool>) {
    use std::sync::atomic::AtomicPtr;
    static PTR: AtomicPtr<AtomicBool> = AtomicPtr::new(std::ptr::null_mut());
    PTR.store(Arc::as_ptr(stop) as *mut AtomicBool, Ordering::SeqCst);
    extern "C" fn on_signal(_: libc::c_int) {
        let p = PTR.load(Ordering::SeqCst);
        if !p.is_null() {
            unsafe {
                (*p).store(true, Ordering::SeqCst);
            }
        }
    }
    unsafe {
        libc::signal(libc::SIGINT, on_signal as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as libc::sighandler_t);
    }
}

#[cfg(not(unix))]
fn daemon_signals(_stop: &Arc<AtomicBool>) {}

/// `tango doctor`: the /doctor checks printed; no session is opened.
fn print_doctor(args: &Args) -> Result<(), String> {
    let cwd = args.cwd.clone().unwrap_or_else(|| std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
    let (config, _, _) = crate::project_config::resolve_config(&cwd);
    let _ = crate::remote_presets::refresh_remote_presets(false, now_ms() as f64, &config);
    let model = match crate::config::try_load_models().and_then(|m| crate::config::pick_model(&m, &config, args.model.as_deref())) {
        Ok(m) => m,
        Err(e) => json!({"id": args.model.clone().unwrap_or_else(|| "(default model)".into()), "problem": e.split('\n').next().unwrap_or("").to_string()}),
    };
    let stdout = std::io::stdout();
    let mut o = stdout.lock();
    for c in crate::doctor::run_doctor(&cwd, &model, &config) {
        let mark = if c.ok { cyan("✓") } else { red("✗") };
        let detail = if c.detail.is_empty() { String::new() } else { format!("  {}", dim(&c.detail)) };
        let _ = writeln!(o, "{mark} {}{detail}", c.name);
    }
    Ok(())
}

/// `tango tui` without an in-process TUI: hand the terminal to the Rust client binary.
fn spawn_tui(args: &Args) -> i32 {
    let exe = std::env::current_exe().map(|p| p.to_path_buf()).unwrap_or_default();
    let root = exe.parent().and_then(std::path::Path::parent).map(|p| p.to_path_buf()).unwrap_or_default();
    let bin = std::env::var_os("TANGO_TUI").map(std::path::PathBuf::from).unwrap_or_else(|| root.join("tui").join("target").join("release").join("tango-tui"));
    if !bin.exists() {
        eprintln!("{}", red(&format!("TUI not built: {}\n  build it with: cd {} && cargo build --release", bin.display(), root.join("tui").display())));
        return 1;
    }
    let mut cmd = std::process::Command::new(&bin);
    cmd.arg("tui");
    if let Some(r) = &args.resume {
        cmd.env("TANGO_RESUME", r);
    } else if args.pick {
        cmd.env("TANGO_PICK_SESSION", "1");
    } else if args.cont {
        let latest = crate::session::SessionStore::list(&sessions_dir(), false).into_iter().find(|x| x["parent"].is_null());
        match latest {
            None => {
                eprintln!("{}", red("no sessions to continue yet"));
                return 1;
            }
            Some(l) => {
                cmd.env("TANGO_RESUME", l["id"].as_str().unwrap_or(""));
            }
        }
    }
    if let Some(m) = &args.model {
        cmd.env("TANGO_MODEL", m);
    }
    if let Some(l) = &args.language {
        cmd.env("TANGO_LANGUAGE", l);
    }
    if args.yes {
        cmd.env("TANGO_MODE", "auto");
    }
    if args.readonly {
        cmd.env("TANGO_MODE", "readonly");
    }
    let cwd = args.cwd.clone().unwrap_or_else(|| std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
    match cmd.current_dir(cwd).status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => {
            eprintln!("{}", red(&e.to_string()));
            1
        }
    }
}

/// `tango tui`: in-process when the embedding binary is the TUI (`tui`), else spawn it.
fn launch_tui(args: &Args, tui: Option<&dyn Fn(&Args) -> i32>) -> i32 {
    match tui {
        Some(f) => {
            if let Some(r) = &args.resume {
                std::env::set_var("TANGO_RESUME", r);
            } else if args.pick {
                std::env::set_var("TANGO_PICK_SESSION", "1");
            } else if args.cont {
                match crate::session::SessionStore::list(&sessions_dir(), false).into_iter().find(|x| x["parent"].is_null()) {
                    None => {
                        eprintln!("{}", red("no sessions to continue yet"));
                        return 1;
                    }
                    Some(l) => std::env::set_var("TANGO_RESUME", l["id"].as_str().unwrap_or("")),
                }
            }
            if let Some(m) = &args.model {
                std::env::set_var("TANGO_MODEL", m);
            }
            if let Some(l) = &args.language {
                std::env::set_var("TANGO_LANGUAGE", l);
            }
            if args.yes {
                std::env::set_var("TANGO_MODE", "auto");
            }
            if args.readonly {
                std::env::set_var("TANGO_MODE", "readonly");
            }
            if let Some(c) = &args.cwd {
                if std::env::set_current_dir(c).is_err() {
                    eprintln!("{}", red(&format!("cwd: cannot enter {c}")));
                    return 1;
                }
            }
            f(args)
        }
        None => spawn_tui(args),
    }
}

/// The whole command line. `tui` runs the TUI in this process when the binary has one.
pub fn run(argv: Vec<String>, tui: Option<&dyn Fn(&Args) -> i32>) -> i32 {
    let args = match parse_args(&argv) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{}", red(&e));
            return 1;
        }
    };
    // the launch notice follows the interface language too: --language (TANGO_LANGUAGE) over
    // the saved setting over the locale
    let launch_cfg = crate::config::load_config();
    let over = parse_language(&std::env::var("TANGO_LANGUAGE").unwrap_or_default()).filter(|o| *o != "auto").map(String::from);
    let setting = over.unwrap_or_else(|| launch_cfg["language"].as_str().unwrap_or("auto").to_string());
    let launch_lang = interface_language(&setting);
    if let Some(rescued) = crate::misc::rescue_launch_dir(launch_lang) {
        std::env::set_var("TANGO_LAUNCH_NOTICE", rescued);
        if !args.serve && !args.tui {
            let home = crate::paths::home_dir();
            let tail = if launch_lang == "zh" { format!("本次改用 {}", home.display()) } else { format!("using {} this run", home.display()) };
            eprintln!("{}", dim(&format!("{rescued} — {tail}")));
        }
    }
    match main_rest(args, tui) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{}", red(&e));
            1
        }
    }
}

fn main_rest(args: Args, tui: Option<&dyn Fn(&Args) -> i32>) -> Result<i32, String> {
    let (perm, abort): (Shared<PermState>, Arc<AtomicBool>) = (Arc::new(Mutex::new(PermState::new("ask"))), Arc::new(AtomicBool::new(false)));
    if let Some(task) = &args.task {
        return task_main(&args, task, &perm, &abort);
    }
    if args.version {
        print(VERSION);
        return Ok(0);
    }
    if args.help {
        print(&HELP.replace("__V__", VERSION));
        return Ok(0);
    }
    if args.list_models {
        let cfg = crate::config::load_config();
        let _ = crate::remote_presets::refresh_remote_presets(false, now_ms() as f64, &cfg);
        let models = crate::config::try_load_models()?;
        crate::remote_presets::check_gateway_models(&models, now_ms() as f64);
        print_models(&models, cfg["model"].as_str());
        return Ok(0);
    }
    if args.list_sessions {
        let list: Vec<Value> = crate::session::SessionStore::list(&sessions_dir(), false).into_iter().filter(|x| x["parent"].is_null()).collect();
        print_sessions(&list);
        return Ok(0);
    }
    if args.doctor {
        return print_doctor(&args).map(|_| 0);
    }
    if args.yes && args.readonly {
        return Err("--yes and --readonly cannot be combined".into());
    }
    if args.serve {
        return Ok(crate::serve::run(crate::serve::Args { model: args.model.clone(), cwd: args.cwd.clone(), resume: args.resume.clone(), cont: args.cont, readonly: args.readonly, max_tool_rounds: args.max_tool_rounds }));
    }
    if args.tui {
        return Ok(launch_tui(&args, tui));
    }
    // the TUI is the product: an interactive terminal with no prompt opens it
    if !args.repl && args.input.is_none() && std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        return Ok(launch_tui(&args, tui));
    }
    perm.lock().unwrap().mode = if args.yes { "auto" } else if args.readonly { "readonly" } else { "ask" }.to_string();
    if args.format.as_deref() == Some("json") {
        let input = args.input.clone().ok_or("--format json needs a prompt (tango --format json \"<prompt>\")")?;
        // nothing but JSON lines on stdout: open the agent without the REPL's tool printer
        let run = Arc::new(Mutex::new(JsonRun { step: 0, tools: 0, total: [0; 4], cost: 0.0 }));
        let r2 = run.clone();
        let l: Listener = Box::new(move |name: &str, p: &mut Value| r2.lock().unwrap().on(name, p));
        let o = open_agent(&args, perm.clone(), abort.clone(), vec![l])?;
        if let Some(w) = &o.warning {
            eprintln!("⚠ {w}");
        }
        for src in &o.sources {
            if let Some(e) = src["error"].as_str() {
                eprintln!("⚠ 配置文件已跳过：{}（{e}）", src["path"].as_str().unwrap_or(""));
            }
        }
        let sid = o.store.lock().unwrap().id.clone();
        let mut agent = o.agent;
        let code = run_json(&mut agent, &input, &sid, &run);
        agent.end("exit");
        return Ok(code);
    }
    let o = open_repl_agent(&args, &perm, &abort)?;
    let mut agent = o.agent;
    if let Some(input) = args.input.clone() {
        return run_once(&mut agent, &input);
    }
    let cwd = std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    interactive(Repl { agent, store: o.store, project: o.project, perm, models: vec![], cfg0: Value::Null, cwd, abort })?;
    Ok(0)
}
