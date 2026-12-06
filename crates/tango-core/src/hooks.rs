//! Lifecycle hooks: config parsing, matcher, and the ordered runner with exit-2 blocking,
//! stdout JSON (decision/additionalContext/continue), timeouts that kill the process tree.
//! Mirrors src/core/hooks.ts.
use crate::env_file::child_env;
use crate::shell::{hook_stdin, kill_process_tree, shell_invocation, DETACHED};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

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

struct RunResult {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_one(
    cmd: &HookCommand,
    payload: &Value,
    cwd: &str,
    env: &BTreeMap<String, String>,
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
            };
        }
    };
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
                if start.elapsed() >= timeout {
                    kill_process_tree(child.id());
                    timed_out = true;
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    let out = child.wait_with_output();
    if let Some(f) = &stdin.file {
        let _ = std::fs::remove_file(f);
    }
    match out {
        Ok(o) => {
            let mut stderr = String::from_utf8_lossy(&o.stderr).to_string();
            if timed_out {
                stderr += &format!("timed out after {}s", cmd.timeout.unwrap_or(10.0));
            }
            let stdout: String = String::from_utf8_lossy(&o.stdout)
                .chars()
                .take(100_000)
                .collect();
            RunResult {
                code: if timed_out { None } else { o.status.code() },
                stdout,
                stderr,
            }
        }
        Err(err) => RunResult {
            code: None,
            stdout: String::new(),
            stderr: err.to_string(),
        },
    }
}

pub fn run_hooks(
    cfg: &BTreeMap<String, Vec<HookCommand>>,
    event: &str,
    payload: &Value,
    cwd: &str,
    tool: Option<&str>,
    project_dir: Option<&str>,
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
        let r = run_one(cmd, &Value::Object(p), cwd, &env);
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
    fn exit2_blocks_and_context_collects() {
        let mut cfg = BTreeMap::new();
        cfg.insert("PreToolUse".to_string(), parse_hook_entries(&json!([
            {"command":"node -e \"process.stdout.write(JSON.stringify({additionalContext:'from hook'}))\""},
            {"command":"node -e \"process.stderr.write('no rm'); process.exit(2)\""}
        ])));
        let o = run_hooks(
            &cfg,
            "PreToolUse",
            &json!({"tool_name":"bash"}),
            ".",
            Some("bash"),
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
            parse_hook_entries(
                &json!([{"command":"node -e \"setTimeout(()=>{},5000)\"","timeout":0.5}]),
            ),
        );
        let o = run_hooks(&cfg, "Stop", &json!({}), ".", None, None);
        assert!(o.block.is_none());
        assert!(o.stop.is_none());
    }
}
