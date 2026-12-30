//! src/cli.ts: `tango` outside the TUI — one-shot prompts (text or --format json), --models,
//! --sessions, `task`, `doctor`, `serve`, `tui`. `run` is the whole command line.
use crate::agent::{Agent, Inbox, Live, LiveContext, Shared};
use crate::host::{HostBus, HttpModel, Listener, PermState, SharedBus, Toolset};
use crate::serve::{interface_language, parse_language, sessions_dir, Opened, VERSION};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub const HELP: &str = r#"tango __V__ — a light agent harness

usage:
  tango                  fullscreen TUI (new session)
  tango -c               TUI, continue the most recent session started in this directory
  tango -r <id>          TUI, resume a session by id or prefix
  tango -r               TUI, pick the session from a list first, then resume it
  tango -m <model>       pick a model (see --models)
  tango [prompt...]      run one prompt and exit (scripts, pipes)
  tango --models         list models and which have keys
  tango --sessions       list sessions, newest first
    [--idle 7d] [--since 7d] [--state live|closed|archived|trash|pinned]
    [--cwd <dir>] [--search <text>] [--sort created|activity|messages|size]
    [--limit N] [--offset N] [--json]
  tango sessions list    same as --sessions, as a subcommand
  tango sessions gc --idle 7d [--cwd <dir>] [--dry-run | --trash | --purge --yes]
                         [--no-keep-latest]
                         the idle-session collector: dry run by default; --trash moves
                         matches to the recycle bin (recoverable), --purge deletes them
  tango sessions trash <id|alias>…  move sessions to the recycle bin
  tango sessions restore --last | <id>  take back the last trash/archive or one session
  tango sessions purge --trash <id>…    permanently delete from the recycle bin
  tango sessions purge --expired [--days N]  remove what has sat in the recycle bin for
                         trashRetentionDays (default 30) or more
  tango sessions cleanup [--apply] [empty|trash|snapshots|locks|goals|all]
                         the /storage panel from the shell: empty sessions, expired
                         recycle-bin files, orphan snapshots/locks/goals; dry run
                         unless --apply
  tango task             list scheduled tasks
  tango task add <name> <interval:30m|2h> <prompt...> [--mode auto] [--timeout 30m|2h]
  tango task rm <name>   remove a task
  tango task run [--loop]  run due tasks once, or keep running in the foreground
  tango bg [results]     what became of background processes (bash background: true) in this
                          directory — [--cwd <dir>] another one, --all every directory,
                          --format json the lines as they are stored; the next prompt is
                          told these too
  tango serve            JSONL protocol on stdin/stdout for external UIs (TUI, web)
  tango acp              Agent Client Protocol (ACP v1) on stdin/stdout: Zed and other editors
  tango doctor           the /doctor checks in the shell (git, keys, proxy, servers); no session
  tango login [grok]      log in to a provider in the browser (grok: a PKCE session shared with the Grok CLI);
                          no argument shows who is logged in
  tango logout [grok]     forget that login
  tango restart [id…]     ask running sessions to restart themselves on the current binary
                          (none named: all; --except <id> leaves one alone) — each restarts
                          once its running turn ends, and keeps its session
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
    pub doctor: bool,
    /// `tango login [provider]` / `tango logout [provider]` (provider: grok)
    pub login: Option<Vec<String>>,
    pub logout: Option<Vec<String>>,
    /// `tango restart [session…]`: ask running sessions to restart themselves (none named: all)
    pub restart: Option<Vec<String>>,
    /// `--except <session>` with restart: leave that one alone (e.g. the one you are in)
    pub except: Option<String>,
    /// `tango bg [results] [--all] [--format json]`: what became of background processes
    pub bg: bool,
    /// with bg: every directory, not only the current one
    pub all: bool,
    /// `--budget <CNY>`: this run's session cap, over `config.json`'s `budget`
    pub budget: Option<f64>,
    /// `--budget-hard`: a headless run stops at the pause line instead of only warning
    pub budget_hard: bool,
    /// `tango sessions …`: the session manager subcommands (list | gc | trash | restore | purge)
    pub sessions: Option<Vec<String>>,
    /// `--sessions` / `sessions list`: print the rows as one JSON array
    pub json: bool,
    /// only sessions whose last activity is at least N days old (`--idle 7d`)
    pub idle: Option<f64>,
    /// only sessions whose last activity is within N days (`--since 7d`)
    pub since: Option<f64>,
    /// metadata search: name, alias, topic, cwd, branch, id
    pub search: Option<String>,
    /// state filter: live | closed | archived | trash | pinned
    pub state: Option<String>,
    /// sort: created (default) | activity | messages | size
    pub sort: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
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
            "--all" => a.all = true,
            "--format" => {
                let f = next;
                if f != Some("json") && f != Some("text") {
                    return Err(format!(
                        "--format: expected json or text, got {}",
                        f.unwrap_or("(nothing)")
                    ));
                }
                a.format = f.map(String::from);
                i += 1;
            }
            "--max-tool-rounds" => {
                let n = js_number(next);
                if !n.is_some_and(|n| {
                    n.is_finite() && n.fract() == 0.0 && (1.0..=500.0).contains(&n)
                }) {
                    return Err(format!(
                        "--max-tool-rounds: expected an integer 1-500, got {}",
                        next.unwrap_or("(nothing)")
                    ));
                }
                a.max_tool_rounds = n.map(|n| n as u32);
                i += 1;
            }
            "-h" | "--help" => a.help = true,
            "-V" | "--version" => a.version = true,
            "--models" => a.list_models = true,
            "--sessions" => a.list_sessions = true,
            "--json" => a.json = true,
            "--idle" | "--since" => {
                let d = next.and_then(crate::session_index::parse_days);
                if d.is_none() {
                    return Err(format!(
                        "{v}: expected days like 7d (or 7), got {}",
                        next.unwrap_or("(nothing)")
                    ));
                }
                if v == "--idle" {
                    a.idle = d.map(|n| n as f64);
                } else {
                    a.since = d.map(|n| n as f64);
                }
                i += 1;
            }
            "--search" => {
                a.search = next.map(String::from);
                i += 1;
            }
            "--state" => {
                let s = next.unwrap_or("");
                if !["live", "closed", "archived", "trash", "pinned"].contains(&s) {
                    return Err(format!(
                        "--state: expected live, closed, archived, trash or pinned, got {}",
                        next.unwrap_or("(nothing)")
                    ));
                }
                a.state = next.map(String::from);
                i += 1;
            }
            "--sort" => {
                let s = next.unwrap_or("");
                if !["created", "activity", "recent", "messages", "size"].contains(&s) {
                    return Err(format!(
                        "--sort: expected created, activity, messages or size, got {}",
                        next.unwrap_or("(nothing)")
                    ));
                }
                a.sort = next.map(String::from);
                i += 1;
            }
            "--limit" | "--offset" => {
                let n = next.and_then(|s| s.trim().parse::<usize>().ok());
                if n.is_none() {
                    return Err(format!(
                        "{v}: expected a non-negative integer, got {}",
                        next.unwrap_or("(nothing)")
                    ));
                }
                if v == "--limit" {
                    a.limit = n;
                } else {
                    a.offset = n;
                }
                i += 1;
            }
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
            "--except" => {
                a.except = next.map(String::from);
                i += 1;
            }
            "--cwd" => {
                a.cwd = next.map(String::from);
                i += 1;
            }
            "--language" => {
                let value = next;
                if parse_language(value.unwrap_or("")).is_none() {
                    return Err(format!(
                        "--language: expected zh, en or auto, got {}",
                        value.unwrap_or("(nothing)")
                    ));
                }
                a.language = value.map(String::from);
                i += 1;
            }
            "--budget-hard" => a.budget_hard = true,
            "--budget" => {
                let n = js_number(next);
                match n {
                    Some(v) if v > 0.0 => a.budget = Some(v),
                    _ => {
                        return Err(format!(
                            "--budget: expected a positive CNY amount, got {}",
                            next.unwrap_or("(nothing)")
                        ))
                    }
                }
                i += 1;
            }
            other => rest.push(other),
        }
        i += 1;
    }
    match rest.first() {
        Some(&"task") => a.task = Some(rest[1..].iter().map(|s| s.to_string()).collect()),
        Some(&"sessions") => a.sessions = Some(rest[1..].iter().map(|s| s.to_string()).collect()),
        Some(&"serve") => a.serve = true,
        Some(&"tui") => a.tui = true,
        Some(&"doctor") => a.doctor = true,
        Some(&"login") => a.login = Some(rest[1..].iter().map(|s| s.to_string()).collect()),
        Some(&"logout") => a.logout = Some(rest[1..].iter().map(|s| s.to_string()).collect()),
        Some(&"restart") => a.restart = Some(rest[1..].iter().map(|s| s.to_string()).collect()),
        Some(&"bg") => {
            a.bg = true;
            // `bg results` is the long form; anything else after `bg` is not understood
            let tail: Vec<&str> = rest[1..].iter().copied().collect();
            if !tail.is_empty() && tail != ["results"] {
                return Err(format!(
                    "bg: expected `tango bg [results] [--all] [--format json]`, got {}",
                    tail.join(" ")
                ));
            }
        }
        Some(_) => a.input = Some(rest.join(" ")),
        None => {}
    }
    Ok(a)
}

pub type A = Agent<HttpModel, Toolset, SharedBus, LiveContext>;

fn dim(s: &str) -> String {
    format!("\x1b[2m{s}\x1b[0m")
}
fn red(s: &str) -> String {
    format!("\x1b[31m{s}\x1b[0m")
}
fn cyan(s: &str) -> String {
    format!("\x1b[36m{s}\x1b[0m")
}
fn yellow(s: &str) -> String {
    format!("\x1b[33m{s}\x1b[0m")
}

pub fn text_of(m: &Value) -> String {
    m["content"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|b| b["type"] == "text")
                .map(|b| b["text"].as_str().unwrap_or(""))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn text_of_joined(m: &Value) -> String {
    m["content"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|b| b["type"] == "text")
                .map(|b| b["text"].as_str().unwrap_or(""))
                .collect::<String>()
        })
        .unwrap_or_default()
}

/// One line for a tool call in the one-shot tool printer.
fn tool_summary(call: &Value) -> String {
    let i = &call["input"];
    let key = ["command", "path", "url", "query", "pattern"]
        .into_iter()
        .find(|k| i[*k].is_string());
    let detail = match key {
        Some(k) => i[k].as_str().unwrap_or("").to_string(),
        None if i.is_null() => "{}".to_string(),
        None => i.to_string(),
    };
    let cut = if crate::jsstr::len16(&detail) > 90 {
        crate::jsstr::take16(&detail, 90) + "…"
    } else {
        detail
    };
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
pub fn open_agent(
    args: &Args,
    perm: Shared<PermState>,
    abort: Arc<AtomicBool>,
    listeners: Vec<Listener>,
) -> Result<Open, String> {
    open_with_tasks(args, perm, abort, listeners, Arc::new(|_, _| {}))
}

type TaskEvents = Arc<dyn Fn(&str, Value) + Send + Sync>;

fn open_with_tasks(
    args: &Args,
    perm: Shared<PermState>,
    abort: Arc<AtomicBool>,
    listeners: Vec<Listener>,
    task_events: TaskEvents,
) -> Result<Open, String> {
    open_with_scheduled_task(args, perm, abort, listeners, task_events, None)
}

/// `scheduled_task`: Some(name) for a `tango task run` agent, whose bash children carry
/// TANGO_SCHEDULED_TASK_NAME and the actual session ID in its per-agent child env.
fn open_with_scheduled_task(
    args: &Args,
    perm: Shared<PermState>,
    abort: Arc<AtomicBool>,
    listeners: Vec<Listener>,
    task_events: TaskEvents,
    scheduled_task: Option<&str>,
) -> Result<Open, String> {
    let o = crate::serve::open_session(&crate::serve::Args {
        model: args.model.clone(),
        cwd: args.cwd.clone(),
        resume: args.resume.clone(),
        cont: args.cont,
        readonly: args.readonly,
        max_tool_rounds: args.max_tool_rounds,
        budget: args.budget,
        budget_hard: args.budget_hard,
    })?;
    let Opened {
        store,
        cwd,
        moved_from,
        config,
        sources,
        project,
        model,
        chain,
        group,
        effort,
        model_note,
    } = o;
    let task_env = match scheduled_task {
        Some(name) => crate::scheduler::scheduled_child_env(name, &store.id),
        None => BTreeMap::new(),
    };
    let store: Shared<crate::session::SessionStore> = Arc::new(Mutex::new(store));
    let agent = make_agent(
        &store,
        &cwd,
        &config,
        project.as_ref(),
        &model,
        &chain,
        group,
        effort,
        args.max_tool_rounds,
        args.budget,
        args.budget_hard,
        &perm,
        &abort,
        listeners,
        task_events,
        task_env,
    );
    let warning = model_note.or_else(|| {
        if crate::swarm_model_stdio::enabled() {
            None
        } else {
            crate::config::key_problem(&agent.model())
        }
    });
    Ok(Open {
        agent,
        store,
        cwd,
        moved_from,
        warning,
        sources,
        project,
        config,
    })
}

/// makeAgent: one agent on an open session.
#[allow(clippy::too_many_arguments)]
fn make_agent(
    store: &Shared<crate::session::SessionStore>,
    cwd: &str,
    config: &Value,
    project: Option<&Value>,
    model: &Value,
    chain: &[Value],
    group: Option<String>,
    effort: Option<String>,
    max_tool_rounds: Option<u32>,
    cli_budget: Option<f64>,
    cli_hard: bool,
    perm: &Shared<PermState>,
    abort: &Arc<AtomicBool>,
    listeners: Vec<Listener>,
    task_events: TaskEvents,
    child_env: BTreeMap<String, String>,
) -> A {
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
            p.rules = config["permissions"]["allow"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            p.extra_dirs = config["extraDirs"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
        }
    }
    let live = Arc::new(Mutex::new(Live {
        model: model.clone(),
        cwd: cwd.clone(),
        effort,
        system_suffix: None,
        compact_at: 0.75,
        total_cost_usd: 0.0,
        turn_cost_usd: 0.0,
        budget: crate::budget::resolve_with(&config, cli_budget, cli_hard),
        budget_warned: false,
        budget_ignored: false,
        per_call_warned: false,
        cheap_hint_said: false,
        merge_hint_said: false,
        handoff_nudged: false,
        flow: store.lock().unwrap().flow_level(),
        discuss: false,
        discuss_before: None,
        discuss_route: None,
        chain: if chain.is_empty() { vec![model.clone()] } else { chain.to_vec() },
        group,
        skipped: Arc::new(Mutex::new(Vec::new())),
    }));
    let inbox: Shared<Inbox> = Default::default();
    let max_turns = crate::host::resolve_max_turns(max_tool_rounds, &config);
    let sub = {
        let cfg = config.clone();
        let perm = perm.clone();
        let live = live.clone();
        let store = store.clone();
        let inbox = inbox.clone();
        let project_dir = project
            .as_ref()
            .and_then(|p| p["root"].as_str().map(String::from));
        Arc::new(crate::host::SubCtx {
            cfg,
            perm,
            live,
            store,
            inbox,
            mcp: Default::default(),
            project_dir,
            seq: Default::default(),
            running: Default::default(),
            emit: task_events,
            max_turns,
            workers: Default::default(),
            child_env: child_env.clone(),
        })
    };
    let tools = Toolset {
        mcp: Default::default(),
        sub_agents: config["subAgents"].as_array().cloned().unwrap_or_default(),
        task: Some(crate::host::task_runner(sub)),
        ask_secret: None,
        readonly: false,
        child_env,
    };
    let mut bus = HostBus::new(
        &config,
        perm.clone(),
        live.clone(),
        inbox.clone(),
        store.clone(),
        project
            .as_ref()
            .and_then(|p| p["root"].as_str().map(String::from)),
        None,
    );
    bus.listeners.extend(listeners);
    bus.abort = Some(abort.clone());
    let mut agent = A::new(
        store,
        HttpModel,
        tools,
        SharedBus(Arc::new(Mutex::new(bus))),
        LiveContext,
        model,
        &cwd,
    );
    agent.live = live;
    agent.inbox = inbox;
    agent.abort = abort;
    agent.max_turns = max_turns;
    if let Some(r) = config["retries"].as_f64() {
        agent.retries = Some(r.floor().clamp(0.0, crate::modelutil::MAX_RETRIES as f64));
    }
    agent.wait_guard = crate::waitguard::WaitGuard::from_config(&config);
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
            let mut source = crate::modelutil::key_env_name(m)
                .or_else(|| {
                    m["apiKey"]
                        .as_str()
                        .filter(|k| !k.is_empty())
                        .map(|_| "literal key".to_string())
                })
                .unwrap_or_else(|| "no key".to_string());
            if m["provider"] == "xai" && crate::grok_auth::read_entry().is_some()
            {
                source = "grok login".to_string();
            }
            let tag = match m["region"].as_str().filter(|r| !r.is_empty()) {
                Some(r) => format!("{r} · "),
                None => String::new(),
            };
            let note = if has {
                format!("  {tag}{source}")
            } else {
                format!(
                    "  {tag}({})",
                    crate::config::key_problem(m).unwrap_or_default()
                )
            };
            let absent = if crate::remote_presets::is_gateway_absent(m) {
                "网关上已没有 · "
            } else {
                ""
            };
            let efforts = crate::reasoning::efforts_for(m);
            let levels = if efforts.is_empty() {
                String::new()
            } else {
                format!(" · effort {}", efforts.join("/"))
            };
            let id = m["id"].as_str().unwrap_or("");
            let cur = if Some(id) == current {
                cyan("  (current)")
            } else {
                String::new()
            };
            let _ = writeln!(
                o,
                "  {mark} {id}{cur}{}{}",
                dim(&format!("{note}{levels}")),
                if absent.is_empty() {
                    String::new()
                } else {
                    yellow(&format!("  {absent}"))
                }
            );
        }
    }
    let td = crate::paths::tango_dir();
    let _ = writeln!(
        o,
        "{}",
        dim(&format!(
            "\nconfig: {}/config.json · model overrides: {}/models.json",
            td.display(),
            td.display()
        ))
    );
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
            None => s["topic"]
                .as_str()
                .map(|t| crate::jsstr::take16(t, 60))
                .unwrap_or_default(),
        };
        let mut line = String::new();
        pad_end(
            &crate::session::short_id(s["id"].as_str().unwrap_or("")),
            12,
            &mut line,
        );
        line.push_str("  ");
        line.push_str(&crate::jsstr::take16(
            s["createdAt"].as_str().unwrap_or(""),
            16,
        ));
        line.push_str("  ");
        pad_start(&crate::serve::js_num_str(&s["messages"]), 4, &mut line);
        line.push_str(" msgs  ");
        line.push_str(s["cwd"].as_str().unwrap_or(""));
        line.push_str("  ");
        line.push_str(&what);
        let _ = writeln!(o, "{line}");
    }
}

fn cli_lang_zh() -> bool {
    let setting = std::env::var("TANGO_LANGUAGE").unwrap_or_default();
    let setting = crate::serve::parse_language(&setting).unwrap_or("auto");
    crate::serve::interface_language(setting) == "zh"
}

fn out_write(s: &str) {
    let stdout = std::io::stdout();
    let mut o = stdout.lock();
    let _ = o.write_all(s.as_bytes());
    let _ = o.flush();
}

/// The terminal's width in columns for the wrap-aware erase. On a real terminal the kernel's
/// answer (`TIOCGWINSZ` on stdout) is authoritative; `COLUMNS` is only the test/non-tty override
/// (bash and zsh do not export it, and a stale one would over-count rows and over-erase into the
/// shell's earlier output); 80 is the last resort.
fn terminal_columns() -> usize {
    let tty_cols = if std::io::stdout().is_terminal() {
        tty_columns()
    } else {
        0
    };
    pick_columns(tty_cols, std::env::var("COLUMNS").ok().as_deref())
}

/// The width the terminal itself reports for stdout, or 0 when that cannot be known (ioctl
/// failed, zero columns, or a non-unix platform — then `COLUMNS`/80 decide).
#[cfg(unix)]
fn tty_columns() -> usize {
    // SAFETY: `winsize` is plain data, zeroed first; TIOCGWINSZ writes into it and nothing else
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) };
    if r == 0 { ws.ws_col as usize } else { 0 }
}

#[cfg(not(unix))]
fn tty_columns() -> usize {
    0
}

/// Choose a width: a positive kernel tty width first, then `COLUMNS` when it is a positive
/// integer, then 80.
fn pick_columns(tty_cols: usize, columns_env: Option<&str>) -> usize {
    if tty_cols > 0 {
        return tty_cols;
    }
    columns_env
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(80)
}

/// How many physical rows `text` occupies when printed on a terminal `cols` columns wide: each
/// logical line wraps to ceil(display_width / cols) rows, at least one. A trailing newline ends
/// the last content line and leaves the cursor on the next row; it is not a row by itself.
fn wrapped_rows(text: &str, cols: usize) -> usize {
    if text.is_empty() {
        return 0;
    }
    let cols = cols.max(1);
    let line_rows = |line: &str| {
        use unicode_width::UnicodeWidthStr;
        UnicodeWidthStr::width(line).div_ceil(cols).max(1)
    };
    let body = text.strip_suffix('\n').unwrap_or(text);
    body.split('\n').map(line_rows).sum()
}

/// What to write so a discarded partial stops being part of the answer. On a terminal the rows
/// it printed are stepped over upwards and cleared (wrapping included); on a pipe nothing can be
/// taken back, so the retry at least starts on a line of its own instead of continuing the
/// sentence.
fn erase_partial(text: &str, cols: usize, tty: bool) -> String {
    if !tty {
        return "\n".to_string();
    }
    let rows = wrapped_rows(text, cols);
    // a trailing newline leaves the cursor on a fresh row below the text; otherwise the cursor
    // rests on the text's last printed row, so one row fewer is stepped over
    let up = if rows == 0 {
        0
    } else if text.ends_with('\n') {
        rows
    } else {
        rows - 1
    };
    if up == 0 {
        return "\r\x1b[J".to_string();
    }
    format!("\r\x1b[{up}A\x1b[J")
}

/// `tango "<prompt>"`: stream the answer's text, then close the session.
pub fn run_once(agent: &mut A, input: &str) -> Result<i32, String> {
    let mut streamed = false;
    // what the answer being printed has written: `reset` (transport.rs) throws it away and the
    // retry starts again, so the rows it printed have to be taken back off the terminal
    let mut shown = String::new();
    let cols = terminal_columns();
    let tty = std::io::stdout().is_terminal();
    agent.flow_once = agent.live.lock().unwrap().flow.enabled();
    let r = agent.prompt(input, vec![], None, &mut |ev: &Value| {
        match ev["type"].as_str().unwrap_or("") {
            "text" => {
                let d = ev["delta"].as_str().unwrap_or("");
                streamed = true;
                shown.push_str(d);
                out_write(d);
            }
            "reset" if streamed => {
                out_write(&erase_partial(&shown, cols, tty));
                streamed = false;
                shown.clear();
            }
            _ => {}
        }
    });
    out_write("\n");
    let stop = match r {
        Ok(m) => {
            let stop = m["stopReason"].as_str().unwrap_or("stop").to_string();
            if stop == "omit_images" && !streamed {
                out_write(&format!(
                    "{}\n",
                    crate::modelutil::text_only_notice(cli_lang_zh())
                ));
                streamed = true;
            }
            stop
        }
        Err(e) => {
            agent.end("exit");
            return Err(e.message());
        }
    };
    agent.end("exit");
    if !streamed && stop != "aborted" {
        eprintln!("{}", dim("[model returned no text]"));
    }
    // P0-3: the bill. A one-shot run is the case where the cost is easiest to miss — the process
    // exits and the terminal scrolls — so it says what it spent, in CNY, on stderr (stdout stays
    // the answer alone, for a pipe). Silent when nothing was spent or the price is unknown.
    if let Some(bill) = session_bill(agent) {
        eprintln!("{}", dim(&bill));
    }
    Ok(if stop == "aborted" {
        eprintln!("{}", dim("[interrupted]"));
        130
    } else {
        0
    })
}

/// The end-of-session bill for a headless run, in CNY: how many calls, the four token kinds, the
/// total, and the priciest steps. `None` when the session spent nothing or the model has no price
/// table — a confident `¥0.00` for an unpriced model would be a lie, and the caller stays silent.
fn session_bill(agent: &A) -> Option<String> {
    if !crate::cost::priced(&agent.model()) {
        return None;
    }
    let bill = agent.bill();
    if bill.usage.iter().all(|n| *n == 0) && bill.total_usd <= 0.0 {
        return None;
    }
    Some(crate::budget::summary(
        cli_lang_zh(),
        bill.calls,
        bill.usage,
        crate::cost::usd_to_cny(bill.total_usd, crate::cost::cny_rate()),
        &bill.priciest,
    ))
}

/// `tango --format json "<prompt>"` (src/headless.ts): one JSON object per line on stdout.
#[derive(Default)]
pub struct JsonRun {
    step: u64,
    tools: u64,
    total: [u64; 4],
    cost: f64,
    // main/sub breakdown (subAgentUsage is [input, output, cacheRead, cacheWrite], subAgentCostUsd
    // is its total; mainUsage/mainCostUsd are the remainder). Legacy total/cost stay the sum.
    main_usage: [u64; 4],
    main_cost: f64,
    sub_usage: [u64; 4],
    sub_cost: f64,
}

fn emit_line(event: Value) {
    out_write(&format!("{event}\n"));
}

pub const JSON_TOOL_OUTPUT_CHARS: usize = 2000;

impl JsonRun {
    fn account(&mut self, event: &Value) {
        for (i, key) in ["input", "output", "cacheRead", "cacheWrite"].iter().enumerate() {
            self.total[i] += event["usage"][*key].as_u64().unwrap_or(0);
        }
        self.cost += event["costUsd"].as_f64().unwrap_or(0.0);
    }

    /// Same as `account`, plus the main/sub split. `sub` is true for sub-agent task reports
    /// (foreground and background alike); everything else (parent turn_end) lands on `main`.
    fn account_split(&mut self, event: &Value, sub: bool) {
        self.account(event);
        let lane = if sub { &mut self.sub_usage } else { &mut self.main_usage };
        let cost_lane = if sub { &mut self.sub_cost } else { &mut self.main_cost };
        for (i, key) in ["input", "output", "cacheRead", "cacheWrite"].iter().enumerate() {
            lane[i] += event["usage"][*key].as_u64().unwrap_or(0);
        }
        *cost_lane += event["costUsd"].as_f64().unwrap_or(0.0);
    }

    fn usage_json(u: &[u64; 4]) -> Value {
        json!({"input": u[0], "output": u[1], "cacheRead": u[2], "cacheWrite": u[3]})
    }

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
            "omit_images" => self.emit(json!({"type": "notice", "text": crate::modelutil::text_only_notice(cli_lang_zh())})),
            "flow_model" | "flow_unavailable" => self.emit(json!({"type":"notice", "text":flow_model_text(p)})),
            "flow_effort" => self.emit(json!({"type":"notice", "text":flow_effort_text(p)})),
            "reviewing" => self.emit(json!({"type": "notice", "text": crate::agent::reviewing_notice(cli_lang_zh())})),
            "turn_end" => {
                let u = &p["usage"];
                self.account_split(p, false);
                // P0-3 names this frame specifically: `costUsd` keeps its meaning and the CNY
                // figures ride beside it, the step's own cost and the session total so far.
                let rate = crate::cost::cny_rate();
                let step_cost = p["costUsd"].as_f64().unwrap_or(0.0);
                let session = self.cost;
                self.emit(json!({"type": "step_finish", "step": self.step, "stopReason": p["stopReason"], "usage": u,
                    "costUsd": crate::serve::jsnum(step_cost),
                    "costCny": crate::serve::jsnum(crate::cost::usd_to_cny(step_cost, rate)),
                    "sessionCostCny": crate::serve::jsnum(crate::cost::usd_to_cny(session, rate)),
                    "sessionCostUsd": crate::serve::jsnum(session),
                    "cnyRate": crate::serve::jsnum(rate)}));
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
        emit_line(
            json!({"type": "start", "session": session_id, "model": agent.model()["id"], "cwd": agent.cwd()}),
        );
    }
    agent.flow_once = agent.live.lock().unwrap().flow.enabled();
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
        let r = run.lock().unwrap();
        // P0-3: the bill, in CNY beside the USD the accounting uses, so a headless run reports
        // what it cost without the caller having to know the rate.
        let rate = crate::cost::cny_rate();
        let d = json!({"type": "done", "session": session_id, "stopReason": stop, "steps": r.step, "toolCalls": r.tools, "usage": {"input": r.total[0], "output": r.total[1], "cacheRead": r.total[2], "cacheWrite": r.total[3]}, "mainUsage": JsonRun::usage_json(&r.main_usage), "subAgentUsage": JsonRun::usage_json(&r.sub_usage), "costUsd": crate::serve::jsnum(r.cost), "costCny": crate::serve::jsnum(crate::cost::usd_to_cny(r.cost, rate)), "cnyRate": crate::serve::jsnum(rate), "costPriced": crate::cost::priced(&agent.model()), "mainCostUsd": crate::serve::jsnum(r.main_cost), "subAgentCostUsd": crate::serve::jsnum(r.sub_cost), "ms": t0.elapsed().as_millis() as u64});
        emit_line(d);
    }
    code
}

fn print(s: &str) {
    out_write(&format!("{s}\n"));
}

fn tty_out() -> bool {
    std::io::stdout().is_terminal()
}

fn stderr_lines(o: &Open, red_style: bool) {
    let paint = |s: &str| if red_style { red(s) } else { s.to_string() };
    if let Some(w) = &o.warning {
        eprintln!("{}", paint(&format!("⚠ {w}")));
    }
    for src in &o.sources {
        if let Some(e) = src["error"].as_str() {
            eprintln!(
                "{}",
                paint(&format!(
                    "⚠ 配置文件已跳过：{}（{e}）",
                    src["path"].as_str().unwrap_or("")
                ))
            );
        }
    }
}

fn flow_model_text(p: &Value) -> String {
    let group = p["group"].as_str().unwrap_or("?");
    match (p["to"].as_str(), cli_lang_zh()) {
        (Some(id), true) => format!("[flow] 本轮模型：{group} → {id}"),
        (Some(id), false) => format!("[flow] Model this round: {group} → {id}"),
        (None, true) => format!("[flow] {group} 组不可用，保留会话模型"),
        (None, false) => format!("[flow] No usable {group} model; keeping the session model"),
    }
}

fn flow_effort_text(p: &Value) -> String {
    let from = p["from"].as_str().unwrap_or("off");
    let to = p["to"].as_str().unwrap_or("");
    if cli_lang_zh() { format!("[flow] 本轮推理力度：{from} → {to}") }
    else { format!("[flow] Effort this round: {from} → {to}") }
}

/// The one-shot's one-line tool printer (TTY only) and retry notes on stderr, after the gate.
fn cli_listeners() -> Vec<Listener> {
    let before: Listener = Box::new(|name: &str, p: &mut Value| {
        if matches!(name, "flow_model" | "flow_unavailable") && tty_out() {
            out_write(&format!("{}\n", dim(&flow_model_text(p))));
        }
        if name == "flow_effort" && tty_out() {
            out_write(&format!("{}\n", dim(&flow_effort_text(p))));
        }
        if name == "reviewing" && tty_out() {
            out_write(&format!("{}\n", dim(crate::agent::reviewing_notice(cli_lang_zh()))));
        }
        if name == "before_tool" && tty_out() {
            let call = &p["call"];
            out_write(&format!(
                "{}\n",
                dim(&format!(
                    "⚙ {} {}",
                    call["name"].as_str().unwrap_or(""),
                    tool_summary(call)
                ))
            ));
        }
    });
    let retry: Listener = Box::new(|name: &str, p: &mut Value| {
        if name == "model_switch" {
            eprintln!(
                "{}",
                dim(&format!(
                    "↯ {} failed ({}), switching to {}",
                    p["from"].as_str().unwrap_or("?"),
                    p["why"].as_str().unwrap_or(""),
                    p["to"].as_str().unwrap_or("?")
                ))
            );
        }
        if name == "retry" {
            eprintln!(
                "{}",
                dim(&crate::modelutil::retry_text(
                    p["attempt"].as_u64().unwrap_or(0),
                    p["max"].as_u64().unwrap_or(0),
                    p["reason"].as_str().unwrap_or(""),
                    p["delayMs"].as_f64().unwrap_or(0.0)
                ))
            );
        }
    });
    vec![before, retry]
}

/// host.openAgent + the one-shot's warnings (stderr) and tool printer.
fn open_cli_agent(
    args: &Args,
    perm: &Shared<PermState>,
    abort: &Arc<AtomicBool>,
) -> Result<Open, String> {
    open_cli_agent_with_scheduled_task(args, perm, abort, None)
}

fn open_cli_agent_with_scheduled_task(
    args: &Args,
    perm: &Shared<PermState>,
    abort: &Arc<AtomicBool>,
    scheduled_task: Option<&str>,
) -> Result<Open, String> {
    let o = open_with_scheduled_task(
        args,
        perm.clone(),
        abort.clone(),
        cli_listeners(),
        Arc::new(|_, _| {}),
        scheduled_task,
    )?;
    stderr_lines(&o, true);
    if let Some((zh, en)) = crate::gateways::hub_key_notice() {
        eprintln!("{}", dim(if cli_lang_zh() { &zh } else { &en }));
    }
    // a one-shot has no trust prompt: gated project keys stay off until trusted in the TUI
    if let Some(p) = o.project.as_ref().filter(|p| p["trusted"] != json!(true)) {
        let gated: Vec<&str> = p["gated"]
            .as_array()
            .map(|a| a.iter().filter_map(|g| g.as_str()).collect())
            .unwrap_or_default();
        if !gated.is_empty() {
            eprintln!(
                "{}",
                dim(&format!(
                    "项目配置中的 {} 未生效（项目未信任，可在 tango TUI 中确认）",
                    gated.join(", ")
                ))
            );
        }
    }
    Ok(o)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct RunOutcome {
    ok: bool,
    timed_out: bool,
    output: String,
    quiet: bool,
}

/// One scheduled task: a headless prompt in its own session; a quiet run leaves no session.
fn run_task(t: &Value, args: &Args, perm: &Shared<PermState>) -> Result<RunOutcome, String> {
    let task_name = t["name"].as_str().unwrap_or("").to_string();
    perm.lock().unwrap().mode = if t["mode"] == "auto" {
        "auto".into()
    } else {
        "readonly".into()
    };
    let mut a = args.clone();
    a.input = None;
    a.resume = None;
    a.cont = false;
    a.cwd = t["cwd"]
        .as_str()
        .filter(|c| !c.is_empty())
        .map(String::from)
        .or_else(|| args.cwd.clone());
    a.yes = t["mode"] == "auto";
    let timeout = crate::scheduler::task_timeout(t)?;
    let task_abort = Arc::new(AtomicBool::new(false));
    let o = open_cli_agent_with_scheduled_task(&a, perm, &task_abort, Some(&task_name))?;
    let mut agent = o.agent;
    let timeout = timeout.or_else(|| {
        agent.wait_guard.as_ref().and_then(|guard| {
            let minutes = guard.turn_minutes();
            (minutes > 0.0).then_some(minutes)
        })
    });
    if let Some(minutes) = timeout {
        if let Some(guard) = agent.wait_guard.as_mut() {
            guard.set_turn_minutes(minutes);
        } else {
            agent.wait_guard = Some(crate::waitguard::WaitGuard::new(crate::waitguard::Limits {
                sleep_seconds: 0.0,
                minutes: 0.0,
                repeats: 0,
                turn_minutes: minutes,
            }));
        }
    }
    // Start only once agent setup is complete: startup time is not task execution time.
    let timeout_timer = timeout.map(|minutes| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(minutes * 60.0);
        if let Some(guard) = agent.wait_guard.as_mut() {
            guard.align_deadline(deadline);
        }
        crate::scheduler::abort_at(task_abort.clone(), deadline)
    });
    let prompt = agent.prompt(t["prompt"].as_str().unwrap_or(""), vec![], None, &mut |_| {});
    let timed_out = timeout_timer.is_some_and(|timer| timer.finish());
    let _ = task_abort.compare_exchange(true, false, Ordering::SeqCst, Ordering::SeqCst);
    if timed_out {
        agent.end("timeout");
        return Ok(RunOutcome {
            ok: false,
            timed_out: true,
            output: format!("[task timed out after {} minutes]", timeout.unwrap()),
            quiet: false,
        });
    }
    agent.end("exit");
    let msg = prompt.map_err(|e| e.message())?;
    let text = crate::jsstr::trim(&text_of(&msg)).to_string();
    let quiet = crate::scheduler::is_quiet(&text);
    if quiet {
        let _ = o.store.lock().unwrap().remove();
    }
    let stop = msg["stopReason"].as_str().unwrap_or("stop");
    let output = crate::scheduler::summarize_output(
        &if text.is_empty() {
            format!("[no text; stopReason={stop}]")
        } else {
            text
        },
        800,
    );
    let hook = if quiet {
        None
    } else {
        crate::scheduler::feishu_webhook()
    };
    if let Some(h) = hook {
        if let Err(e) = crate::scheduler::send_feishu(
            &h,
            &format!("tango · {}", t["name"].as_str().unwrap_or("")),
            &output,
        ) {
            eprintln!("{}", red(&format!("feishu: {e}")));
        }
    }
    Ok(RunOutcome {
        ok: stop != "error" && stop != "aborted",
        timed_out: false,
        output,
        quiet,
    })
}

/// `tango restart [session…] [--except <session>]`: every named running session restarts
/// itself (none named: all of them), each once its current turn, if any, has ended. A session
/// matches by id prefix. Returns the exit code.
/// `tango bg [results]`: the background-process results on disk — for the current (or
/// `--cwd`) directory, or every directory with `--all`. What the next prompt is told, readable
/// from outside the session: after a restart, from another session, from a script.
fn bg_main(args: &Args) -> Result<i32, String> {
    use std::io::Write;
    let root = crate::paths::tango_dir();
    let out = std::io::stdout();
    let mut out = out.lock();
    if args.all {
        // one line per directory that has results, then its lines
        let dir = root.join("bg-results");
        let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
            .unwrap_or_default();
        files.sort();
        let mut any = false;
        for f in files {
            let lines: Vec<Value> = std::fs::read_to_string(&f)
                .ok()
                .map(|s| s.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
                .unwrap_or_default();
            if lines.is_empty() {
                continue;
            }
            any = true;
            let json = args.format.as_deref() == Some("json");
            if !json {
                let cwd = lines.last().and_then(|l| l["cwd"].as_str()).unwrap_or("?");
                writeln!(out, "{} {}", dim("=="), cwd).ok();
            }
            for l in lines {
                write!(out, "{}", bg_line(&l, args)).ok();
            }
        }
        if !any {
            writeln!(out, "no background results yet").ok();
        }
        return Ok(0);
    }
    let cwd = args
        .cwd
        .clone()
        .map(std::path::PathBuf::from)
        .unwrap_or(std::env::current_dir().map_err(|e| e.to_string())?);
    let cwd = cwd.canonicalize().unwrap_or(cwd);
    let lines = crate::bgresults::read(&cwd.to_string_lossy());
    if lines.is_empty() {
        writeln!(out, "no background results for {}", cwd.display()).ok();
        return Ok(0);
    }
    for l in lines {
        write!(out, "{}", bg_line(&l, args)).ok();
    }
    Ok(0)
}

/// One stored line as a person reads it — or as it is stored, with --json.
fn bg_line(l: &Value, args: &Args) -> String {
    if args.format.as_deref() == Some("json") {
        return format!("{l}\n");
    }
    use crate::session::iso_of;
    let ended = l["endedAt"].as_u64().unwrap_or(0);
    let how = if let Some(sig) = l["signal"].as_str() {
        format!("killed ({sig})")
    } else {
        format!(
            "exit {}",
            l["exit"].as_i64().map(|c| c.to_string()).unwrap_or_else(|| "null".into())
        )
    };
    let secs = ended.saturating_sub(l["startedAt"].as_u64().unwrap_or(0)) / 1000;
    let mut s = format!(
        "{} {} pid {} · {} · ran {}s · {}\n",
        dim(&iso_of(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(ended))),
        l["id"].as_str().unwrap_or("?"),
        l["pid"].as_u64().unwrap_or(0),
        how,
        secs,
        l["command"].as_str().unwrap_or("")
    );
    let o = l["output"].as_str().unwrap_or("").trim();
    if !o.is_empty() {
        for line in o.lines() {
            s.push_str(&format!("{}  {}\n", dim("│"), line));
        }
    }
    s
}

fn restart_main(args: &Args, wanted: &[String]) -> Result<i32, String> {
    use std::io::Write;
    let live: Vec<String> = crate::session_lock::live_session_locks()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let mut out = std::io::stdout();
    if live.is_empty() {
        writeln!(out, "no running tango session").ok();
        return Ok(1);
    }
    // --except: leave one alone (the session you are typing in, typically)
    let mut skip: Vec<String> = Vec::new();
    if let Some(x) = &args.except {
        let hit = resolve_session(&live, x)?;
        skip.push(hit);
    }
    let targets: Vec<String> = if wanted.is_empty() {
        live.iter().filter(|id| !skip.contains(id)).cloned().collect()
    } else {
        let mut v = Vec::new();
        for w in wanted {
            let hit = resolve_session(&live, w)?;
            if !v.contains(&hit) {
                v.push(hit);
            }
        }
        v.retain(|id| !skip.contains(id));
        v
    };
    if targets.is_empty() {
        return Err("restart: nothing left to restart after --except".into());
    }
    crate::restart::request(&targets).map_err(|e| format!("restart: {e}"))?;
    writeln!(
        out,
        "restart requested for {} session(s); each restarts itself when its turn, if one runs, ends:",
        targets.len()
    )
    .ok();
    for id in &targets {
        writeln!(out, "  {}", crate::session::short_id(id)).ok();
    }
    Ok(0)
}

/// A session by id, its last '-' part or a prefix, or an alias — the way `/resume` and
/// `/send` take one.
fn resolve_session(live: &[String], want: &str) -> Result<String, String> {
    let stores = crate::session::SessionStore::list(&crate::serve::sessions_dir(), true);
    let alias_of = |id: &str| -> Option<String> {
        stores
            .iter()
            .find(|s| s["id"].as_str() == Some(id))
            .and_then(|s| s["alias"].as_str())
            .filter(|a| !a.is_empty())
            .map(String::from)
    };
    resolve_session_with(live, want, &alias_of)
}

/// `resolve_session` over an alias lookup: an exact alias wins, otherwise id matches and
/// alias equals/prefix matches are candidates together (case-insensitive).
fn resolve_session_with(
    live: &[String],
    want: &str,
    alias_of: &dyn Fn(&str) -> Option<String>,
) -> Result<String, String> {
    let q = want.to_lowercase();
    let exact: Vec<&String> = live
        .iter()
        .filter(|id| alias_of(id).is_some_and(|a| a.eq_ignore_ascii_case(want)))
        .collect();
    let hits: Vec<&String> = if exact.len() == 1 {
        exact
    } else {
        live.iter()
            .filter(|id| {
                crate::session::session_id_answers(id, &q)
                    || alias_of(id).is_some_and(|a| {
                        let a = a.to_lowercase();
                        a == q || (!q.is_empty() && a.starts_with(&q))
                    })
            })
            .collect()
    };
    match hits.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(format!(
            "restart: no running session matches \"{want}\" ({})",
            live.iter().map(|i| crate::session::short_id(i)).collect::<Vec<_>>().join(", ")
        )),
        many => Err(format!(
            "restart: \"{want}\" matches {} sessions: {}",
            many.len(),
            many.iter().map(|i| crate::session::short_id(i)).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// `tango task list | add | rm | run [--loop]`.
fn task_main(
    args: &Args,
    rest: &[String],
    perm: &Shared<PermState>,
    _abort: &Arc<AtomicBool>,
) -> Result<i32, String> {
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
                Some(l) => format!(
                    "{} {}",
                    crate::jsstr::take16(l["ts"].as_str().unwrap_or(""), 16),
                    if l["ok"] == json!(true) {
                        "ok"
                    } else {
                        "FAILED"
                    }
                ),
                None => "never".to_string(),
            };
            let mode = t["mode"]
                .as_str()
                .filter(|m| !m.is_empty())
                .unwrap_or("readonly");
            let _ = writeln!(
                o,
                "{}  every {}m  {mode}  last: {l}",
                t["name"].as_str().unwrap_or(""),
                crate::serve::js_num_str(&t["everyMinutes"])
            );
            let _ = writeln!(
                o,
                "{}",
                dim(&format!(
                    "  {}",
                    crate::jsstr::take16(t["prompt"].as_str().unwrap_or(""), 110)
                ))
            );
        }
        let _ = writeln!(
            o,
            "{}",
            dim("\ntasks run while any tango window or `tango serve` is open · run due now: tango task run")
        );
        return Ok(0);
    }
    if sub == "add" {
        let name = a.get(1).filter(|s| !s.is_empty());
        let every = a.get(2).filter(|s| !s.is_empty());
        let (Some(name), Some(every)) = (name, every) else {
            return Err("usage: tango task add <name> <interval:30m|2h> <prompt...>".into());
        };
        let mut words = a[3..].iter().map(String::as_str);
        let mut prompt = Vec::new();
        let mut mode = "readonly";
        let mut timeout = None;
        while let Some(word) = words.next() {
            match word {
                "--mode" => {
                    mode = words.next().filter(|v| matches!(*v, "auto" | "readonly"))
                        .ok_or("--mode must be auto or readonly (headless tasks never ask)")?;
                }
                "--timeout" => {
                    let v = words.next().ok_or("--timeout requires a duration (e.g. 30m)")?;
                    timeout = Some(crate::scheduler::parse_timeout(v)?);
                }
                _ => prompt.push(word),
            }
        }
        let prompt = prompt.join(" ");
        if prompt.trim().is_empty() {
            return Err("task add requires a non-empty prompt".into());
        }
        let mut task = json!({
            "name": name, "prompt": prompt, "mode": mode,
            "everyMinutes": crate::scheduler::parse_interval(every)?,
            "cwd": std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
        });
        if let Some(minutes) = timeout {
            task["timeoutMinutes"] = json!(minutes);
        }
        crate::scheduler::add_task(task)?;
        print(&dim(&format!(
            "task \"{name}\" added; runs while a tango window is open (now: tango task run)"
        )));
        return Ok(0);
    }
    if sub == "rm" {
        let Some(n) = a.get(1).filter(|s| !s.is_empty()) else {
            return Err("usage: tango task rm <name>".into());
        };
        let gone = crate::scheduler::remove_task(n)?;
        print(&dim(&format!(
            "removed \"{}\"",
            gone["name"].as_str().unwrap_or("")
        )));
        return Ok(0);
    }
    if sub == "run" {
        let p = perm.clone();
        let args2 = args.clone();
        let mut runner = move |t: &Value| {
            run_task(t, &args2, &p).map(|r| crate::scheduler::RunResult {
                ok: r.ok,
                output: r.output,
                quiet: r.quiet,
                timed_out: r.timed_out,
            })
        };
        if !a.iter().any(|x| x == "--loop") {
            // TUI/serve-spawned workers arrive already holding the lock (TANGO_TASK_LOCK_FD);
            // a manual run takes it itself and steps aside when another tango is on it
            let inherited = crate::scheduler::take_inherited_leader();
            let _leader = if inherited {
                None
            } else {
                match crate::scheduler::try_acquire_leader() {
                    Some(g) => Some(g),
                    None => {
                        print(&dim("another tango is already running due tasks"));
                        return Ok(0);
                    }
                }
            };
            let done = crate::scheduler::run_due_once(&mut runner);
            // the lock file goes away with this sweep; the inherited descriptor held it
            if inherited {
                crate::scheduler::unlink_leader_file();
            }
            done?;
            return Ok(0);
        }
        let _leader = match crate::scheduler::try_acquire_leader() {
            Some(g) => g,
            None => {
                print(&dim("another tango is already running due tasks"));
                return Ok(0);
            }
        };
        print(&dim("tango task loop: ctrl-c to stop"));
        let stop = Arc::new(AtomicBool::new(false));
        daemon_signals(&stop);
        crate::scheduler::daemon_loop(runner, 1.0, &stop);
        return Ok(0);
    }
    Err(format!(
        "unknown task command \"{sub}\" (list | add | rm | run [--loop])"
    ))
}

/// ctrl-c / SIGTERM end the foreground task loop.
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
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
    }
}

#[cfg(not(unix))]
fn daemon_signals(_stop: &Arc<AtomicBool>) {}

/// `tango doctor`: the /doctor checks printed; no session is opened.
fn print_doctor(args: &Args) -> Result<(), String> {
    let cwd = args.cwd.clone().unwrap_or_else(|| {
        std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    let (config, _, _) = crate::project_config::resolve_config(&cwd);
    let model = match crate::config::pick_model_with_catalogs(&config, args.model.as_deref()) {
        Ok((_, m)) => m,
        Err(e) => {
            json!({"id": args.model.clone().unwrap_or_else(|| "(default model)".into()), "problem": e})
        }
    };
    let stdout = std::io::stdout();
    let mut o = stdout.lock();
    for c in crate::doctor::run_doctor(&cwd, &model, &config) {
        let mark = if c.ok { cyan("✓") } else { red("✗") };
        // a multi-line finding (the no-key how-to) keeps its lines, indented under the first
        let detail = if c.detail.is_empty() {
            String::new()
        } else {
            let indent = " ".repeat(
                c.name
                    .chars()
                    .map(|ch| if ch as u32 > 0x2e7f { 2 } else { 1 })
                    .sum::<usize>()
                    + 4,
            );
            format!("  {}", dim(&c.detail.replace('\n', &format!("\n{indent}"))))
        };
        let _ = writeln!(o, "{mark} {}{detail}", c.name);
    }
    Ok(())
}

/// `tango tui` without an in-process TUI: hand the terminal to the Rust client binary.
fn spawn_tui(args: &Args) -> i32 {
    let exe = std::env::current_exe()
        .map(|p| p.to_path_buf())
        .unwrap_or_default();
    let root = exe
        .parent()
        .and_then(std::path::Path::parent)
        .map(|p| p.to_path_buf())
        .unwrap_or_default();
    let bin = std::env::var_os("TANGO_TUI")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            root.join("tui")
                .join("target")
                .join("release")
                .join("tango-tui")
        });
    if !bin.exists() {
        eprintln!(
            "{}",
            red(&format!(
                "TUI not built: {}\n  build it with: cd {} && cargo build --release",
                bin.display(),
                root.join("tui").display()
            ))
        );
        return 1;
    }
    let mut cmd = std::process::Command::new(&bin);
    cmd.arg("tui");
    if let Some(r) = &args.resume {
        cmd.env("TANGO_RESUME", r);
    } else if args.pick {
        cmd.env("TANGO_PICK_SESSION", "1");
    } else if args.cont {
        // the newest session of this directory, not of the whole machine
        let latest = std::env::current_dir().ok().and_then(|d| crate::session::SessionStore::latest_in(&sessions_dir(), &d));
        match latest {
            None => {
                eprintln!("{}", red("no session of this directory to continue yet"));
                return 1;
            }
            Some(l) => {
                cmd.env("TANGO_RESUME", &l);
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
    let cwd = args.cwd.clone().unwrap_or_else(|| {
        std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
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
                match crate::session::SessionStore::latest_in(
                    &sessions_dir(),
                    &std::env::current_dir().unwrap_or_else(|_| ".".into()),
                ) {
                    None => {
                        eprintln!("{}", red("no session of this directory to continue yet"));
                        return 1;
                    }
                    Some(l) => std::env::set_var("TANGO_RESUME", l),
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
    let over = parse_language(&std::env::var("TANGO_LANGUAGE").unwrap_or_default())
        .filter(|o| *o != "auto")
        .map(String::from);
    let setting = over.unwrap_or_else(|| {
        launch_cfg["language"]
            .as_str()
            .unwrap_or("auto")
            .to_string()
    });
    let launch_lang = interface_language(&setting);
    if let Some(rescued) = crate::misc::rescue_launch_dir(launch_lang) {
        std::env::set_var("TANGO_LAUNCH_NOTICE", rescued);
        if !args.serve && !args.tui {
            let home = crate::paths::home_dir();
            let tail = if launch_lang == "zh" {
                format!("本次改用 {}", home.display())
            } else {
                format!("using {} this run", home.display())
            };
            eprintln!("{}", dim(&format!("{rescued} — {tail}")));
        }
    }
    let code = match main_rest(args, tui) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{}", red(&e));
            1
        }
    };
    // a one-shot / task run ends here: stop every `bash` background process it started
    crate::processes::stop_all(crate::processes::STOP_ALL_GRACE_MS);
    code
}

fn main_rest(args: Args, tui: Option<&dyn Fn(&Args) -> i32>) -> Result<i32, String> {
    if crate::swarm_model_stdio::enabled() {
        if let Some(m) = args.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if m != crate::swarm_model_stdio::MODEL_ID {
                return Err(crate::swarm_model_stdio::refusal_message(m));
            }
        }
    }
    let (perm, abort): (Shared<PermState>, Arc<AtomicBool>) = (
        Arc::new(Mutex::new(PermState::new("ask"))),
        Arc::new(AtomicBool::new(false)),
    );
    if let Some(task) = &args.task {
        return task_main(&args, task, &perm, &abort);
    }
    if let Some(sessions) = &args.restart {
        return restart_main(&args, sessions);
    }
    if args.bg {
        return bg_main(&args);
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
        crate::gateways::refresh_catalogs(now_ms());
        let models = crate::config::try_load_models()?;
        crate::remote_presets::check_gateway_models(&models, now_ms() as f64);
        print_models(&models, cfg["model"].as_str());
        return Ok(0);
    }
    if args.list_sessions {
        return crate::session_cli::list_cmd(&args);
    }
    if let Some(rest) = &args.sessions {
        return crate::session_cli::sessions_cmd(&args, rest);
    }
    if args.doctor {
        return print_doctor(&args).map(|_| 0);
    }
    if let Some(rest) = &args.login {
        return login_cmd(rest);
    }
    if let Some(rest) = &args.logout {
        return logout_cmd(rest);
    }
    if args.yes && args.readonly {
        return Err("--yes and --readonly cannot be combined".into());
    }
    if args.serve {
        return Ok(crate::serve::run(crate::serve::Args {
            model: args.model.clone(),
            cwd: args.cwd.clone(),
            resume: args.resume.clone(),
            cont: args.cont,
            readonly: args.readonly,
            max_tool_rounds: args.max_tool_rounds,
            budget: args.budget,
            budget_hard: args.budget_hard,
        }));
    }
    if args.tui {
        return Ok(launch_tui(&args, tui));
    }
    // the TUI is the product: an interactive terminal with no prompt opens it
    if args.input.is_none() && std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        return Ok(launch_tui(&args, tui));
    }
    perm.lock().unwrap().mode = if args.yes {
        "auto"
    } else if args.readonly {
        "readonly"
    } else {
        "ask"
    }
    .to_string();
    if args.format.as_deref() == Some("json") {
        let input = args
            .input
            .clone()
            .ok_or("--format json needs a prompt (tango --format json \"<prompt>\")")?;
        // nothing but JSON lines on stdout: open the agent without the tool printer
        let run = Arc::new(Mutex::new(JsonRun {
            step: 0,
            tools: 0,
            total: [0; 4],
            cost: 0.0,
            main_usage: [0; 4],
            main_cost: 0.0,
            sub_usage: [0; 4],
            sub_cost: 0.0,
        }));
        let r2 = run.clone();
        let l: Listener = Box::new(move |name: &str, p: &mut Value| r2.lock().unwrap().on(name, p));
        // Child calls do not pass through the parent's turn_end listener. Count each
        // completed task once without inventing extra parent steps or streaming its text.
        // Every task_done (foreground and background alike) is the child's single
        // accounting moment; nothing extra is printed for it beyond the done summary.
        let totals = run.clone();
        let tasks: TaskEvents = Arc::new(move |name, payload| {
            if name == "task_done" {
                totals.lock().unwrap().account_split(&payload, true);
            }
        });
        let o = open_with_tasks(&args, perm.clone(), abort.clone(), vec![l], tasks)?;
        if let Some(w) = &o.warning {
            eprintln!("⚠ {w}");
        }
        for src in &o.sources {
            if let Some(e) = src["error"].as_str() {
                eprintln!(
                    "⚠ 配置文件已跳过：{}（{e}）",
                    src["path"].as_str().unwrap_or("")
                );
            }
        }
        let sid = o.store.lock().unwrap().id.clone();
        let mut agent = o.agent;
        // `--format json` is a script's interface: nobody is there to answer the budget pause,
        // so the gate warns and continues (unless budget.hard asked otherwise)
        agent.interactivity = crate::budget::Interactivity::Headless;
        // P1-2: a read-only run is exploration, so its small lookups are batched automatically
        agent.readonly = args.readonly;
        let code = run_json(&mut agent, &input, &sid, &run);
        agent.end("exit");
        return Ok(code);
    }
    let o = open_cli_agent(&args, &perm, &abort)?;
    let mut agent = o.agent;
    // a one-shot `tango "…"` run is over when it answers: there is no one to ask about the budget
    agent.interactivity = crate::budget::Interactivity::Headless;
    agent.readonly = args.readonly;
    let input = args.input.unwrap_or_default();
    run_once(&mut agent, &input)
}

/// `tango login [grok]`: no argument shows the status.
pub fn login_cmd(rest: &[String]) -> Result<i32, String> {
    let provider = rest.first().map(String::as_str).unwrap_or("");
    if !provider.is_empty() && provider != "grok" {
        return Err(format!("login: unknown provider \"{provider}\" (grok)"));
    }
    if provider.is_empty() {
        let s = crate::grok_auth::status()?;
        if s["loggedIn"] == true {
            let email = s["email"].as_str().unwrap_or("");
            print(&dim(&format!(
                "grok: logged in as {email} (token expires {}){}",
                s["expiresAt"].as_str().unwrap_or(""),
                if s["expired"] == true {
                    " — expired; refreshes on next use"
                } else {
                    ""
                }
            )));
        } else {
            print(&dim("grok: not logged in — tango login grok"));
        }
        return Ok(0);
    }
    let e = crate::grok_auth::login(&|line| eprintln!("{}", dim(&line)))?;
    let email = e["email"]
        .as_str()
        .filter(|e| !e.is_empty())
        .unwrap_or("(no email returned)");
    print(&format!(
        "grok: logged in as {email} — session written to {} (the Grok CLI reads the same file)",
        crate::grok_auth::auth_file().display()
    ));
    Ok(0)
}

/// `tango logout [grok]`
pub fn logout_cmd(rest: &[String]) -> Result<i32, String> {
    let provider = rest.first().map(String::as_str).unwrap_or("grok");
    if provider != "grok" {
        return Err(format!("logout: unknown provider \"{provider}\" (grok)"));
    }
    crate::grok_auth::logout()?;
    print(&dim("grok: logged out"));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::{
        bg_line, erase_partial, parse_args, pick_columns, terminal_columns, wrapped_rows, JsonRun,
    };
    use serde_json::json;

    /// A logical line wider than the terminal wraps onto more physical rows, so the erase has
    /// to count those rows too — otherwise the earlier wrapped rows stay on screen.
    #[test]
    fn wrapped_rows_counts_terminal_wrapping() {
        assert_eq!(wrapped_rows("", 20), 0);
        assert_eq!(wrapped_rows("short", 20), 1);
        assert_eq!(wrapped_rows(&"x".repeat(50), 20), 3, "50 chars at 20 columns");
        assert_eq!(wrapped_rows(&"x".repeat(20), 20), 1, "exactly one row");
        assert_eq!(wrapped_rows(&"x".repeat(21), 20), 2);
        // a wrapped first line, a short second line, and a trailing partial line
        assert_eq!(
            wrapped_rows(&format!("{}\nshort\nxy", "x".repeat(50)), 20),
            3 + 1 + 1
        );
        // a trailing newline ends the last content line; it is not a row of its own
        assert_eq!(wrapped_rows(&format!("{}\n", "x".repeat(50)), 20), 3);
        assert_eq!(wrapped_rows("a\nb\n", 20), 2);
        assert_eq!(wrapped_rows("a\n\nb", 20), 3);
        // display width, not bytes: CJK takes two cells
        assert_eq!(wrapped_rows(&"中".repeat(11), 20), 2, "22 cells wrap to two rows");
    }

    /// A discarded partial must leave the terminal clean: back over the rows it printed and
    /// clear them; through a pipe, where nothing can be taken back, at least break the line.
    #[test]
    fn a_discarded_partial_is_erased_on_a_terminal_and_broken_on_a_pipe() {
        // 50 chars on a 20-column terminal: 3 rows, cursor on the third -> step up 2
        assert_eq!(erase_partial(&"x".repeat(50), 20, true), "\r\x1b[2A\x1b[J");
        // two complete lines: cursor on the fresh third row -> step up 2
        assert_eq!(erase_partial("a\nb\n", 20, true), "\r\x1b[2A\x1b[J");
        // one line, no newline: cursor sits on it, just clear to the end
        assert_eq!(erase_partial("hello", 20, true), "\r\x1b[J");
        assert_eq!(erase_partial("", 20, true), "\r\x1b[J", "nothing printed");
        assert_eq!(erase_partial("a\nb", 20, false), "\n");
        // wrapped line with a newline: 3 rows plus cursor on the next row -> step up 3
        assert_eq!(
            erase_partial(&format!("{}\n", "x".repeat(50)), 20, true),
            "\r\x1b[3A\x1b[J"
        );
    }

    /// A real tty's kernel width wins over `COLUMNS` (which bash/zsh do not export, so a stale 80
    /// fallback would over-count rows on a wide terminal and erase too far); `COLUMNS` is the
    /// override for a non-tty run (tests, pipes) when it is a positive integer; 80 otherwise.
    #[test]
    fn terminal_width_prefers_the_tty_then_columns_then_80() {
        assert_eq!(pick_columns(132, Some("20")), 132, "the tty width is authoritative");
        assert_eq!(pick_columns(0, Some("20")), 20, "COLUMNS pins a non-tty width");
        assert_eq!(pick_columns(0, Some(" 40 ")), 40);
        assert_eq!(pick_columns(0, Some("0")), 80, "zero is not a width");
        assert_eq!(pick_columns(0, Some("wide")), 80);
        assert_eq!(pick_columns(0, None), 80);
        assert!(terminal_columns() > 0, "always a usable width");
        // forced COLUMNS feeds straight into the erase math: 50 chars on 20 columns -> step up 2
        let cols = pick_columns(0, Some("20"));
        assert_eq!(erase_partial(&"x".repeat(50), cols, true), "\r\x1b[2A\x1b[J");
    }

    /// P0-3 names `step_finish` specifically: the step's own cost and the session total, in CNY
    /// beside the USD the accounting uses. A script reading the JSONL sees what it has spent
    /// without knowing the rate.
    #[test]
    fn the_step_finish_frame_carries_both_currencies_and_the_session_total() {
        let run = std::sync::Arc::new(std::sync::Mutex::new(JsonRun::default()));
        let mut r = JsonRun { step: 3, ..Default::default() };
        r.account_split(
            &json!({"usage": {"input": 1_000_000, "output": 1_000, "cacheRead": 0, "cacheWrite": 0},
                    "costUsd": 2.5}),
            false,
        );
        let rate = crate::cost::cny_rate();
        let step_cost = 2.5;
        let session = r.cost;
        let frame = json!({"type": "step_finish", "step": r.step,
            "costUsd": crate::serve::jsnum(step_cost),
            "costCny": crate::serve::jsnum(crate::cost::usd_to_cny(step_cost, rate)),
            "sessionCostCny": crate::serve::jsnum(crate::cost::usd_to_cny(session, rate)),
            "sessionCostUsd": crate::serve::jsnum(session)});
        assert_eq!(frame["costUsd"], json!(2.5));
        assert_eq!(frame["sessionCostUsd"], json!(2.5), "one step so far");
        assert!((frame["costCny"].as_f64().unwrap() - 2.5 * rate).abs() < 1e-9);
        assert!((frame["sessionCostCny"].as_f64().unwrap() - 2.5 * rate).abs() < 1e-9);
        // the session total accumulates across steps while the step figure stays per-step
        r.account_split(
            &json!({"usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0},
                    "costUsd": 0.5}),
            false,
        );
        assert!((r.cost - 3.0).abs() < 1e-12, "the session total moved on: {}", r.cost);
        drop(run);
    }

    /// `tango bg` and its forms reach the CLI, not a prompt; `--format json` is the existing
    /// flag (there is no `--json`).
    #[test]
    fn bg_args_parse_for_the_cli() {
        for argv in [vec!["bg"], vec!["bg", "results"]] {
            let a = parse_args(&argv.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap();
            assert!(a.bg && !a.all && a.input.is_none(), "{argv:?}");
        }
        let a = parse_args(&["bg".into(), "--all".into(), "--cwd".into(), "/x".into(), "--format".into(), "json".into()]).unwrap();
        assert!(a.bg && a.all && a.cwd.as_deref() == Some("/x"));
        assert_eq!(a.format.as_deref(), Some("json"));
        let e = parse_args(&["bg".into(), "foo".into()]).unwrap_err();
        assert!(e.contains("expected `tango bg [results]"), "{e}");
        let e = parse_args(&["bg".into(), "--nope".into()]).unwrap_err();
        assert!(e.contains("expected `tango bg [results]"), "unknown flag: {e}");
        // the word on its own is still a prompt
        let a = parse_args(&["bgresult".into()]).unwrap();
        assert!(!a.bg && a.input.is_some());
    }

    /// The line as a person reads it carries what the next prompt is told: how it ended, how
    /// long it ran, the command, and the tail.
    #[test]
    fn a_bg_line_reads_like_the_announcement() {
        let l = json!({"id": "p3", "pid": 777, "command": "gh run watch 1", "exit": 1, "signal": null,
            "startedAt": 1_000u64, "endedAt": 61_000u64, "output": "a\nb"});
        let s = bg_line(&l, &parse_args(&["bg".into()]).unwrap());
        assert!(s.contains("p3 pid 777"), "{s}");
        assert!(s.contains("exit 1"), "{s}");
        assert!(s.contains("ran 60s"), "{s}");
        assert!(s.contains("gh run watch 1"), "{s}");
        assert!(s.contains("  b\n"), "the tail, indented: {s}");
        let j = bg_line(&l, &parse_args(&["bg".into(), "--format".into(), "json".into()]).unwrap());
        let back: serde_json::Value = serde_json::from_str(j.trim()).unwrap();
        assert_eq!(back["command"], "gh run watch 1", "as stored: {j}");
        let killed = json!({"id": "p1", "pid": 1, "command": "x", "exit": null, "signal": "SIGTERM",
            "startedAt": 0u64, "endedAt": 5u64, "output": ""});
        let s = bg_line(&killed, &parse_args(&["bg".into()]).unwrap());
        assert!(s.contains("killed (SIGTERM)"), "{s}");
        assert!(!s.contains("│"), "no output, no tail: {s}");
    }

    /// `tango restart` and its arguments reach the CLI, not the TUI or a prompt.
    #[test]
    /// `--budget-hard`: the explicit override that makes a headless run stop at the pause line.
    #[test]
    fn budget_hard_flag_parses() {
        let a = parse_args(&["--budget-hard".into(), "hi".into()]).unwrap();
        assert!(a.budget_hard);
        assert_eq!(a.budget, None, "the hard flag is independent of the amount");
        let both = parse_args(&["--budget".into(), "5".into(), "--budget-hard".into()]).unwrap();
        assert_eq!(both.budget, Some(5.0));
        assert!(both.budget_hard);
        assert!(!parse_args(&["hi".into()]).unwrap().budget_hard, "off unless asked");
        // and it reaches the resolved budget
        let b = crate::budget::resolve_with(&serde_json::json!({}), Some(5.0), true);
        assert!(b.hard);
        assert_eq!(b.pause_cny, 5.0);
    }

    #[test]
    fn budget_flag_parses_and_rejects_nonsense() {
        let a = parse_args(&["--budget".into(), "3".into(), "hi".into()]).unwrap();
        assert_eq!(a.budget, Some(3.0));
        // the flag is the most explicit setting, so it is carried into this run
        let a2 = parse_args(&["--budget".into(), "0.5".into()]).unwrap();
        assert_eq!(a2.budget, Some(0.5));
        // a bare flag, a zero, a negative and a word are all refused with a message, not a panic
        for bad in [
            vec!["--budget".to_string()],
            vec!["--budget".into(), "0".into()],
            vec!["--budget".into(), "-5".into()],
            vec!["--budget".into(), "cheap".into()],
        ] {
            let e = parse_args(&bad).unwrap_err();
            assert!(e.contains("--budget"), "{bad:?} -> {e}");
        }
        // and with no flag there is no override
        assert_eq!(parse_args(&["hi".into()]).unwrap().budget, None);
    }

    fn restart_args_parse_for_the_cli() {
        let a = parse_args(&["restart".into()]).unwrap();
        assert_eq!(a.restart, Some(vec![]), "none named: every running session");
        let a = parse_args(&["restart".into(), "abc".into(), "--except".into(), "def".into()]).unwrap();
        assert_eq!(a.restart, Some(vec!["abc".into()]));
        assert_eq!(a.except.as_deref(), Some("def"));
        assert!(a.input.is_none(), "not a prompt");
        // the words after a plain argument still form a prompt
        let a = parse_args(&["explain".into(), "this".into()]).unwrap();
        assert!(a.restart.is_none() && a.input.is_some());
    }

    #[test]
    fn restart_accepts_a_running_sessions_alias_too() {
        let live = vec![
            "aaaaaaaa-1111-4222-8333-bbbbbbbbbbbb".to_string(),
            "cccccccc-1111-4222-8333-dddddddddddd".to_string(),
        ];
        let alias_of = |id: &str| match id {
            "aaaaaaaa-1111-4222-8333-bbbbbbbbbbbb" => Some("投稿".to_string()),
            "cccccccc-1111-4222-8333-dddddddddddd" => Some("deploy".to_string()),
            _ => None,
        };
        assert_eq!(
            super::resolve_session_with(&live, "投稿", &alias_of).unwrap(),
            live[0],
            "an exact alias resolves"
        );
        assert_eq!(
            super::resolve_session_with(&live, "DEP", &alias_of).unwrap(),
            live[1],
            "alias is case-insensitive and a unique prefix resolves"
        );
        assert_eq!(
            super::resolve_session_with(&live, "bbbb", &alias_of).unwrap(),
            live[0],
            "an id prefix still works"
        );
        assert!(super::resolve_session_with(&live, "nope", &alias_of).is_err());
    }

    #[test]
    fn scheduled_task_agent_carries_its_name_and_actual_session_id() {
        let _g = crate::env_guard();
        let saved_home = std::env::var_os("TANGO_HOME");
        let saved_stdio = std::env::var_os("TANGO_SWARM_MODEL_STDIO");
        let dir = std::env::temp_dir().join(format!("tango-sched-agent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("TANGO_HOME", &dir);
        std::env::set_var("TANGO_SWARM_MODEL_STDIO", "1");
        let args = super::Args { cwd: Some(dir.to_string_lossy().into_owned()), ..Default::default() };
        let perm = std::sync::Arc::new(std::sync::Mutex::new(super::PermState::new("ask")));
        let abort = std::sync::Arc::new(super::AtomicBool::new(false));
        let o = super::open_with_scheduled_task(
            &args,
            perm,
            abort,
            vec![],
            std::sync::Arc::new(|_, _| {}),
            Some("nightly digest"),
        )
        .expect("open a scheduled task agent");
        let sid = o.store.lock().unwrap().id.clone();
        assert!(!sid.is_empty());
        assert_eq!(
            o.agent.tools.child_env.get(crate::scheduler::SCHEDULED_TASK_NAME_ENV).map(String::as_str),
            Some("nightly digest")
        );
        assert_eq!(
            o.agent.tools.child_env.get(crate::scheduler::SCHEDULED_SESSION_ID_ENV).map(String::as_str),
            Some(sid.as_str())
        );
        // A normal agent gets no scheduled-task env.
        let plain = super::open_with_scheduled_task(
            &args,
            std::sync::Arc::new(std::sync::Mutex::new(super::PermState::new("ask"))),
            std::sync::Arc::new(super::AtomicBool::new(false)),
            vec![],
            std::sync::Arc::new(|_, _| {}),
            None,
        )
        .expect("open a plain agent");
        assert!(plain.agent.tools.child_env.is_empty());
        match saved_home {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        match saved_stdio {
            Some(v) => std::env::set_var("TANGO_SWARM_MODEL_STDIO", v),
            None => std::env::remove_var("TANGO_SWARM_MODEL_STDIO"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
