//! Lifecycle hooks: config parsing, matcher, and the ordered runner with exit-2 blocking,
//! stdout JSON (decision/additionalContext/continue), timeouts that kill the process tree.
//! Mirrors src/core/hooks.ts.
use crate::env_file::child_env;
use crate::shell::{hook_stdin, kill_process_tree, shell_invocation, DETACHED};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// How long a hook's output is drained after the hook itself is gone: a background descendant
/// that kept the pipes must not hold the turn (the Bash tool drains the same way).
pub const HOOK_DRAIN: Duration = Duration::from_millis(100);

fn interrupted(abort: Option<&Arc<AtomicBool>>) -> bool {
    abort.is_some_and(|a| a.load(Ordering::Relaxed))
}

pub const HOOK_EVENTS: &[&str] = &[
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "UserPromptSubmit",
    "Stop",
    "StopFailure",
    "SessionStart",
    "SessionEnd",
    "PreCompact",
    "PostCompact",
    "InstructionsLoaded",
    "CwdChanged",
    "Notification",
    "SubagentStart",
    "SubagentStop",
    "TaskCreated",
    "TaskCompleted",
];

#[derive(Clone, Debug)]
pub struct HookCommand {
    pub matcher: Option<String>,
    pub command: String,
    pub timeout: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct HookOutcome {
    pub block: Option<String>,
    pub context: Vec<String>,
    pub stop: Option<String>,
}

pub fn parse_hook_json(stdout: &str) -> Value {
    let t = stdout.trim();
    if !t.starts_with('{') {
        return json!({});
    }
    let Ok(o) = serde_json::from_str::<Value>(t) else {
        return json!({});
    };
    if !o.is_object() {
        return json!({});
    }
    let mut out = Map::new();
    if o["decision"] == "approve" || o["decision"] == "block" {
        out.insert("decision".into(), o["decision"].clone());
    }
    if let Some(r) = o["reason"].as_str() {
        out.insert("reason".into(), json!(r));
    }
    if let Some(c) = o["additionalContext"].as_str() {
        if !c.trim().is_empty() {
            out.insert("additionalContext".into(), json!(c));
        }
    }
    if let Some(c) = o["continue"].as_bool() {
        out.insert("continue".into(), json!(c));
    }
    if let Some(s) = o["stopReason"].as_str() {
        out.insert("stopReason".into(), json!(s));
    }
    Value::Object(out)
}

pub fn parse_hook_entries(raw: &Value) -> Vec<HookCommand> {
    let Some(arr) = raw.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in arr {
        if !e.is_object() {
            continue;
        }
        let matcher = e["matcher"].as_str().map(String::from);
        let inner: Vec<&Value> = match e["hooks"].as_array() {
            Some(a) => a.iter().collect(),
            None => vec![e],
        };
        for h in inner {
            let Some(cmd) = h["command"].as_str() else {
                continue;
            };
            if cmd.trim().is_empty() {
                continue;
            }
            if h.get("type").is_some() && h["type"] != "command" {
                continue;
            }
            let timeout = h["timeout"].as_f64().filter(|t| *t > 0.0);
            out.push(HookCommand {
                matcher: matcher.clone(),
                command: cmd.to_string(),
                timeout,
            });
        }
    }
    out
}

pub fn merge_hook_configs(sources: &[Value]) -> BTreeMap<String, Vec<HookCommand>> {
    let mut merged: BTreeMap<String, Vec<HookCommand>> = BTreeMap::new();
    for src in sources {
        if !src.is_object() {
            continue;
        }
        for ev in HOOK_EVENTS {
            let cmds = parse_hook_entries(&src[ev]);
            if !cmds.is_empty() {
                merged.entry(ev.to_string()).or_default().extend(cmds);
            }
        }
    }
    merged
}

pub fn hook_matches(matcher: Option<&str>, tool: Option<&str>) -> bool {
    let Some(m) = matcher else { return true };
    if m.is_empty() || m == "*" || tool.is_none() {
        return true;
    }
    match regex::Regex::new(&format!("^(?:{m})$")) {
        Ok(re) => re.is_match(tool.unwrap()),
        Err(_) => false,
    }
}

/// A hook's output, read on its own thread: the turn takes what arrived within `HOOK_DRAIN`.
struct HookPipe {
    handle: std::thread::JoinHandle<String>,
    /// Windows reads never block, so they stop when told; a Unix read is woken by EOF alone
    stop: Arc<AtomicBool>,
}

#[cfg(not(windows))]
fn drain<R: Read + Send + 'static>(mut pipe: Option<R>) -> HookPipe {
    let stop = Arc::new(AtomicBool::new(false));
    let handle = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(p) = pipe.as_mut() {
            let mut buf = [0u8; 8192];
            loop {
                match p.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => text.push_str(&String::from_utf8_lossy(&buf[..n])),
                }
            }
        }
        text
    });
    HookPipe { handle, stop }
}

/// Windows: the read never blocks (PeekNamedPipe), so it ends when `stop` is set.
#[cfg(windows)]
fn drain<R: Read + std::os::windows::io::AsRawHandle + Send + 'static>(
    pipe: Option<R>,
) -> HookPipe {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let handle = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(p) = pipe {
            let handle = p.as_raw_handle();
            crate::shell::drain_pipes(
                vec![crate::shell::windows_pipe(p, handle)],
                &flag,
                |s| text.push_str(s),
            );
        }
        text
    });
    HookPipe { handle, stop }
}

fn settled(readers: Vec<HookPipe>) -> (String, String) {
    let deadline = std::time::Instant::now() + HOOK_DRAIN;
    while std::time::Instant::now() < deadline && readers.iter().any(|r| !r.handle.is_finished()) {
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut out = Vec::new();
    for r in readers {
        let handle = r.handle;
        if !handle.is_finished() {
            // the hook left a background descendant holding the pipe: stop reading what it
            // may still print (Unix cannot, and drops the handle instead of joining it)
            r.stop.store(true, Ordering::Relaxed);
            let until = std::time::Instant::now() + HOOK_DRAIN;
            while !handle.is_finished() && std::time::Instant::now() < until {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        out.push(if handle.is_finished() { handle.join().unwrap_or_default() } else { String::new() });
    }
    (out.first().cloned().unwrap_or_default(), out.get(1).cloned().unwrap_or_default())
}

struct RunResult {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    /// the interrupt reached this hook: it was killed, and none of its output counts
    aborted: bool,
}

fn run_one(
    cmd: &HookCommand,
    payload: &Value,
    cwd: &str,
    env: &BTreeMap<String, String>,
    abort: Option<&Arc<AtomicBool>>,
) -> RunResult {
    let inv = shell_invocation(&cmd.command, true, true);
    let stdin = hook_stdin(&serde_json::to_string(payload).unwrap());
    let mut e = env.clone();
    for (k, v) in &stdin.env {
        e.insert(k.clone(), v.clone());
    }
    let mut command = Command::new(&inv.file);
    command
        .args(&inv.args)
        .current_dir(cwd)
        .envs(&e)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        if DETACHED {
            command.process_group(0);
        }
    }
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(err) => {
            if let Some(f) = &stdin.file {
                let _ = std::fs::remove_file(f);
            }
            return RunResult {
                code: None,
                stdout: String::new(),
                stderr: err.to_string(),
                aborted: false,
            };
        }
    };
    let readers = vec![drain(child.stdout.take()), drain(child.stderr.take())];
    if let Some(p) = &stdin.payload {
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(p.as_bytes());
        }
    } else if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(b"");
    }
    let timeout = Duration::from_secs_f64(cmd.timeout.unwrap_or(10.0));
    let start = std::time::Instant::now();
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                // an interrupt (Ctrl+C) reaches a running hook like any other command
                if interrupted(abort) || start.elapsed() >= timeout {
                    kill_process_tree(child.id());
                    timed_out = start.elapsed() >= timeout && !interrupted(abort);
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    let status = child.wait();
    if let Some(f) = &stdin.file {
        let _ = std::fs::remove_file(f);
    }
    let aborted = interrupted(abort);
    let (stdout, stderr) = settled(readers);
    let mut stderr = stderr;
    if timed_out {
        stderr += &format!("timed out after {}s", cmd.timeout.unwrap_or(10.0));
    }
    RunResult {
        code: if timed_out || aborted {
            None
        } else {
            status.ok().and_then(|s| s.code())
        },
        stdout: stdout.chars().take(100_000).collect(),
        stderr,
        aborted,
    }
}

pub fn run_hooks(
    cfg: &BTreeMap<String, Vec<HookCommand>>,
    event: &str,
    payload: &Value,
    cwd: &str,
    tool: Option<&str>,
    project_dir: Option<&str>,
    abort: Option<&Arc<AtomicBool>>,
) -> HookOutcome {
    let mut extra = BTreeMap::new();
    extra.insert(
        "TANGO_PROJECT_DIR".to_string(),
        project_dir.unwrap_or(cwd).to_string(),
    );
    let env = child_env(&extra);
    let mut context: Vec<String> = Vec::new();
    let empty = Vec::new();
    for cmd in cfg.get(event).unwrap_or(&empty) {
        if !hook_matches(cmd.matcher.as_deref(), tool) {
            continue;
        }
        let mut p = match payload {
            Value::Object(m) => m.clone(),
            _ => Map::new(),
        };
        p.insert("hook_event_name".into(), json!(event));
        // an interrupted turn runs no further hook: the next ones are the user's to keep
        if interrupted(abort) {
            break;
        }
        let r = run_one(cmd, &Value::Object(p), cwd, &env, abort);
        if r.aborted {
            break;
        }
        fn with_context(mut o: HookOutcome, context: &[String]) -> HookOutcome {
            if !context.is_empty() {
                o.context = context.to_vec();
            }
            o
        }
        if r.code == Some(2) {
            let reason = r.stderr.trim().chars().take(2000).collect::<String>();
            return with_context(
                HookOutcome {
                    block: Some(if reason.is_empty() {
                        format!("blocked by {event} hook")
                    } else {
                        reason
                    }),
                    ..Default::default()
                },
                &context,
            );
        }
        if r.code != Some(0) {
            eprintln!(
                "{}",
                format!("[hook {event}] exit {:?}: {}", r.code, r.stderr)
                    .chars()
                    .take(500)
                    .collect::<String>()
            );
            continue;
        }
        let j = parse_hook_json(&r.stdout);
        if let Some(c) = j["additionalContext"].as_str() {
            context.push(c.trim().chars().take(10_000).collect());
        }
        if j["decision"] == "block" {
            let reason = j["reason"]
                .as_str()
                .unwrap_or("")
                .trim()
                .chars()
                .take(2000)
                .collect::<String>();
            return with_context(
                HookOutcome {
                    block: Some(if reason.is_empty() {
                        format!("blocked by {event} hook")
                    } else {
                        reason
                    }),
                    ..Default::default()
                },
                &context,
            );
        }
        if j["continue"] == json!(false) {
            let reason = j["stopReason"]
                .as_str()
                .unwrap_or("")
                .trim()
                .chars()
                .take(2000)
                .collect::<String>();
            return with_context(
                HookOutcome {
                    stop: Some(if reason.is_empty() {
                        format!("stopped by {event} hook")
                    } else {
                        reason
                    }),
                    ..Default::default()
                },
                &context,
            );
        }
    }
    HookOutcome {
        context,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_entries_flat_and_nested() {
        let raw = json!([
            {"matcher":"bash","command":"echo hi","timeout":3},
            {"matcher":"edit","hooks":[{"type":"command","command":"echo nested"},{"type":"other","command":"skip"}]},
            {"command":"  "},
            "junk"
        ]);
        let cmds = parse_hook_entries(&raw);
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].matcher.as_deref(), Some("bash"));
        assert_eq!(cmds[1].command, "echo nested");
    }
    #[test]
    fn matcher_anchored_and_bad_pattern() {
        assert!(hook_matches(Some("bash|edit"), Some("bash")));
        assert!(!hook_matches(Some("bash"), Some("bashx")));
        assert!(hook_matches(None, Some("bash")));
        assert!(hook_matches(Some("*"), Some("bash")));
        assert!(!hook_matches(Some("["), Some("bash")));
    }
    #[test]
    fn hook_json_shapes() {
        assert_eq!(parse_hook_json("not json"), json!({}));
        assert_eq!(parse_hook_json("[1]"), json!({}));
        let j = parse_hook_json(
            r#"{"decision":"block","reason":"no","additionalContext":" ctx ","continue":false}"#,
        );
        assert_eq!(j["decision"], "block");
        assert_eq!(j["additionalContext"], " ctx ");
        assert_eq!(j["continue"], false);
    }
    #[test]
    #[cfg(unix)]
    fn exit2_blocks_and_context_collects() {
        let mut cfg = BTreeMap::new();
        cfg.insert(
            "PreToolUse".to_string(),
            parse_hook_entries(&json!([
                {"command":"printf '%s' '{\"additionalContext\":\"from hook\"}'"},
                {"command":"printf '%s' 'no rm' >&2; exit 2"}
            ])),
        );
        let o = run_hooks(
            &cfg,
            "PreToolUse",
            &json!({"tool_name":"bash"}),
            ".",
            Some("bash"),
            None,
            None,
        );
        assert_eq!(o.block.as_deref(), Some("no rm"));
        assert_eq!(o.context, vec!["from hook"]);
    }
    /// The same two hooks written for PowerShell, the shell a hook runs under on Windows.
    #[test]
    #[cfg(windows)]
    fn exit2_blocks_and_context_collects_on_windows() {
        let mut cfg = BTreeMap::new();
        cfg.insert("PreToolUse".to_string(), parse_hook_entries(&json!([
            {"command":"$j = @{additionalContext = 'from hook'} | ConvertTo-Json -Compress; [Console]::Out.Write($j)"},
            {"command":"[Console]::Error.Write('no rm'); exit 2"}
        ])));
        let o = run_hooks(
            &cfg,
            "PreToolUse",
            &json!({"tool_name":"bash"}),
            ".",
            Some("bash"),
            None,
            None,
        );
        assert_eq!(o.block.as_deref(), Some("no rm"));
        assert_eq!(o.context, vec!["from hook"]);
    }
    #[test]
    fn timeout_kills_and_does_not_block() {
        let mut cfg = BTreeMap::new();
        cfg.insert(
            "Stop".to_string(),
            parse_hook_entries(&json!([{"command":"sleep 5","timeout":0.5}])),
        );
        let o = run_hooks(&cfg, "Stop", &json!({}), ".", None, None, None);
        assert!(o.block.is_none());
        assert!(o.stop.is_none());
    }
    #[test]
    fn an_interrupt_kills_a_running_hook_and_skips_the_rest() {
        let mut cfg = BTreeMap::new();
        cfg.insert(
            "PostToolUse".to_string(),
            parse_hook_entries(&json!([
                {"command":"echo before; sleep 30; echo after"},
                {"command":"echo second >> hook-ran.txt"}
            ])),
        );
        let d = std::env::temp_dir().join(format!("tango-hook-abort-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let abort = Arc::new(AtomicBool::new(false));
        let flag = abort.clone();
        let (dir, a) = (d.clone(), abort.clone());
        let t0 = std::time::Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            a.store(true, Ordering::Relaxed);
        });
        let o = run_hooks(
            &cfg,
            "PostToolUse",
            &json!({}),
            dir.to_str().unwrap(),
            Some("bash"),
            None,
            Some(&flag),
        );
        assert!(
            t0.elapsed() < Duration::from_secs(3),
            "the hook outlived the interrupt"
        );
        assert!(o.block.is_none());
        assert!(
            !d.join("hook-ran.txt").exists(),
            "a hook started after the interrupt"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn a_hook_is_not_held_open_by_its_background_child() {
        let mut cfg = BTreeMap::new();
        cfg.insert(
            "Stop".to_string(),
            parse_hook_entries(
                &json!([{"command":"echo from-hook; sh -c 'sleep 8' &", "timeout": 30}]),
            ),
        );
        let t0 = std::time::Instant::now();
        let o = run_hooks(&cfg, "Stop", &json!({}), ".", None, None, None);
        assert!(
            t0.elapsed() < Duration::from_secs(3),
            "a background child held the hook open"
        );
        assert!(o.block.is_none());
    }
}
